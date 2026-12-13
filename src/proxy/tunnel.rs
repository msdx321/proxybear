//! Forwards a local TCP connection over an SSH channel.

use std::{error::Error, fmt, io};

use bytes::{Bytes, BytesMut};
use russh::{ChannelMsg, client};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
};

use crate::app::stats::ProxyStats;

const TUNNEL_BUFFER_SIZE: usize = 64 * 1024;

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub enum TunnelError {
    LocalIo(io::Error),
    Ssh(russh::Error),
}

impl TunnelError {
    pub fn ssh_session_failed(&self) -> bool {
        matches!(self, Self::Ssh(_))
    }
}

impl fmt::Display for TunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalIo(error) => write!(f, "local tunnel I/O failed: {error}"),
            Self::Ssh(error) => write!(f, "SSH tunnel failed: {error}"),
        }
    }
}

impl Error for TunnelError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::LocalIo(error) => Some(error),
            Self::Ssh(error) => Some(error),
        }
    }
}

async fn read_upload(
    reader: &mut (impl AsyncRead + Unpin),
    buf: &mut BytesMut,
) -> io::Result<Bytes> {
    // Fill the unused tail across small reads. Once it gets short, reclaim the
    // allocation if russh has released its slices, or allocate a fresh one.
    if buf.capacity() < 16 * 1024 {
        buf.reserve(TUNNEL_BUFFER_SIZE);
    }
    reader.read_buf(buf).await?;
    Ok(buf.split().freeze())
}

/// Copy data until both sides send EOF or the SSH channel closes.
///
/// The two directions run concurrently so a full SSH window in one direction
/// cannot stall the other.
pub async fn pump(
    mut stream: TcpStream,
    channel: russh::Channel<client::Msg>,
    stats: &ProxyStats,
) -> Result<(), TunnelError> {
    let (mut from_remote, to_remote) = channel.split();
    let (mut local_read, mut local_write) = stream.split();

    let upload = async {
        let mut buf = BytesMut::with_capacity(TUNNEL_BUFFER_SIZE);
        loop {
            let data = read_upload(&mut local_read, &mut buf)
                .await
                .map_err(TunnelError::LocalIo)?;
            if data.is_empty() {
                return to_remote.eof().await.map_err(TunnelError::Ssh);
            }
            stats.add_up(data.len());
            to_remote.data_bytes(data).await.map_err(TunnelError::Ssh)?;
        }
    };
    let remote_eof = Notify::new();
    let download = async {
        while let Some(msg) = from_remote.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    stats.add_down(data.len());
                    local_write
                        .write_all(&data)
                        .await
                        .map_err(TunnelError::LocalIo)?;
                }
                ChannelMsg::Eof => {
                    local_write.shutdown().await.map_err(TunnelError::LocalIo)?;
                    remote_eof.notify_one();
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok(())
    };
    let result = tokio::select! {
        result = download => match result {
            // russh replies to a peer's Close itself, or the session is gone.
            Ok(()) => return Ok(()),
            Err(error) => Err(error),
        },
        result = async {
            upload.await?;
            remote_eof.notified().await;
            Ok(())
        } => result,
    };
    // Unblock a session waiting to deliver data before queuing our Close.
    drop(from_remote);
    let _ = to_remote.close().await;
    result
}
