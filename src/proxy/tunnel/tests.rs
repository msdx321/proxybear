use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use bytes::{Bytes, BytesMut};
use tokio::io::AsyncReadExt;

use super::{TUNNEL_BUFFER_SIZE, read_upload};

// Model russh's packet slicing and ownership without timing SSH or the network.
async fn measure<const OLD: bool>(input: &[u8], chunk: usize, in_flight: usize) -> Duration {
    const PACKET: usize = 32 * 1024;
    let mut wire = Vec::with_capacity(input.len());
    let mut queue = VecDeque::with_capacity(in_flight + 1);
    let mut old = vec![0; TUNNEL_BUFFER_SIZE];
    let mut buf = BytesMut::with_capacity(TUNNEL_BUFFER_SIZE);
    let mut remaining = input;
    let start = Instant::now();
    while !remaining.is_empty() {
        let mut reader = &remaining[..remaining.len().min(chunk)];
        let data = if OLD {
            let n = reader.read(&mut old).await.unwrap();
            Bytes::from(old[..n].to_vec())
        } else {
            read_upload(&mut reader, &mut buf).await.unwrap()
        };
        assert!(!data.is_empty() && data.len() <= TUNNEL_BUFFER_SIZE);
        remaining = &remaining[data.len()..];
        for offset in (0..data.len()).step_by(PACKET) {
            let packet = data.slice(offset..data.len().min(offset + PACKET));
            queue.push_back(packet);
            if queue.len() > in_flight {
                wire.extend_from_slice(&queue.pop_front().unwrap());
            }
        }
    }
    for packet in queue {
        wire.extend_from_slice(&packet);
    }
    let elapsed = start.elapsed();
    assert!(wire == input);
    elapsed
}

#[tokio::test]
#[ignore = "run in release mode with --ignored --nocapture"]
async fn upload_buffer_old_vs_new() {
    let input: Vec<u8> = (0..16 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    for chunk in [64, 1460, 16 * 1024, TUNNEL_BUFFER_SIZE] {
        for in_flight in [0, 10, 32] {
            let mut old = [Duration::ZERO; 9];
            let mut new = old;
            for (i, (before, after)) in old.iter_mut().zip(&mut new).enumerate() {
                if i % 2 == 0 {
                    *before = measure::<true>(&input, chunk, in_flight).await;
                    *after = measure::<false>(&input, chunk, in_flight).await;
                } else {
                    *after = measure::<false>(&input, chunk, in_flight).await;
                    *before = measure::<true>(&input, chunk, in_flight).await;
                }
            }
            old.sort_unstable();
            new.sort_unstable();
            println!(
                "read {chunk} B, in flight {in_flight}, median {:?} -> {:?}",
                old[4], new[4]
            );
        }
    }
}
