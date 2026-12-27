use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use russh::{
    client,
    keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key},
};
use tokio::{
    sync::{OnceCell, oneshot},
    task,
    time::timeout,
};

use crate::{
    app::stats::{HostKeyPrompt, ProxyStats},
    config::{AuthMethod, SshConnectConfig},
};

const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const SSH_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

pub struct Client {
    connector: Arc<Connector>,
    /// Dropped together with the handler when the session task ends.
    _closed: oneshot::Sender<()>,
}

/// Connects the SSH sessions of one proxy run with the settings it started with.
pub struct Connector {
    ssh: SshConnectConfig,
    stats: Arc<ProxyStats>,
    /// Loaded private key shared across every session in this proxy run.
    private_key: OnceCell<Arc<PrivateKey>>,
}

impl Connector {
    pub fn new(ssh: SshConnectConfig, stats: Arc<ProxyStats>) -> Self {
        Self {
            ssh,
            stats,
            private_key: OnceCell::new(),
        }
    }

    /// Connect and authenticate an SSH session.
    ///
    /// The returned receiver resolves once the session has ended for any reason.
    pub async fn connect(
        self: &Arc<Self>,
    ) -> Result<(client::Handle<Client>, oneshot::Receiver<()>)> {
        timeout(SSH_CONNECT_TIMEOUT, self.connect_inner())
            .await
            .with_context(|| {
                format!(
                    "timed out connecting to SSH server {} after {SSH_CONNECT_TIMEOUT:?}",
                    self.ssh.server
                )
            })?
    }

    async fn connect_inner(
        self: &Arc<Self>,
    ) -> Result<(client::Handle<Client>, oneshot::Receiver<()>)> {
        let ssh = &self.ssh;
        tracing::info!(
            event = "ssh_connecting",
            username = %ssh.username,
            server = %ssh.server,
            port = ssh.port,
            auth = ssh.auth_method.as_str(),
            "Connecting to {}@{}:{} (auth={})",
            ssh.username,
            ssh.server,
            ssh.port,
            ssh.auth_method.as_str(),
        );
        let mut ssh_config = client::Config::default();
        ssh_config.nodelay = true;
        ssh_config.keepalive_interval = Some(SSH_KEEPALIVE_INTERVAL);
        let ssh_config = Arc::new(ssh_config);
        let (closed_tx, closed_rx) = oneshot::channel();
        let handler = Client {
            connector: Arc::clone(self),
            _closed: closed_tx,
        };
        let mut session = client::connect(ssh_config, (ssh.server.as_str(), ssh.port), handler)
            .await
            .map_err(|error| {
                if matches!(
                    error.downcast_ref::<russh::Error>(),
                    Some(russh::Error::UnknownKey)
                ) {
                    anyhow!(
                        "SSH host key for {} is not trusted; verify it in Settings",
                        ssh.server
                    )
                } else {
                    error.context(format!("failed to connect SSH server {}", ssh.server))
                }
            })?;

        match ssh.auth_method {
            AuthMethod::Password => {
                authenticate_password(&mut session, &ssh.username, &ssh.ssh_password).await?
            }
            AuthMethod::Key => {
                tracing::info!(
                    event = "ssh_authenticating",
                    auth = "key",
                    key_path = %ssh.key_path,
                    "Authenticating with public key"
                );
                let key_pair = self.load_private_key().await?;
                authenticate_public_key(&mut session, &ssh.username, key_pair).await?
            }
        }

        tracing::info!(
            event = "ssh_authenticated",
            "SSH authenticated successfully"
        );
        Ok((session, closed_rx))
    }

    async fn load_private_key(self: &Arc<Self>) -> Result<Arc<PrivateKey>> {
        self.private_key
            .get_or_try_init(|| async {
                let connector = Arc::clone(self);
                task::spawn_blocking(move || {
                    let ssh = &connector.ssh;
                    let passphrase =
                        (!ssh.key_password.is_empty()).then_some(ssh.key_password.as_str());
                    load_secret_key(&ssh.key_path, passphrase)
                        .map(Arc::new)
                        .context("failed to load SSH key")
                })
                .await
                .context("SSH key loader task failed")?
            })
            .await
            .cloned()
    }
}

async fn authenticate_password(
    session: &mut client::Handle<Client>,
    username: &str,
    password: &str,
) -> Result<()> {
    tracing::info!(
        event = "ssh_authenticating",
        auth = "password",
        "Authenticating with password"
    );
    let auth_result = session
        .authenticate_password(username, password)
        .await
        .context("SSH password authentication failed")?;
    if !auth_result.success() {
        bail!("SSH password authentication was rejected");
    }
    Ok(())
}

async fn authenticate_public_key(
    session: &mut client::Handle<Client>,
    username: &str,
    key_pair: Arc<PrivateKey>,
) -> Result<()> {
    let hash_alg = if key_pair.algorithm().is_rsa() {
        session.best_supported_rsa_hash().await?.flatten()
    } else {
        None
    };
    let auth_result = session
        .authenticate_publickey(username, PrivateKeyWithHashAlg::new(key_pair, hash_alg))
        .await
        .context("SSH public key authentication failed")?;
    if !auth_result.success() {
        bail!("SSH public key authentication was rejected");
    }
    Ok(())
}

impl client::Handler for Client {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = server_public_key
            .public_key()
            .fingerprint(HashAlg::Sha256)
            .to_string();
        let ssh = &self.connector.ssh;
        if ssh.host_fingerprint.as_ref() == Some(&fingerprint) {
            return Ok(true);
        }
        // Unknown or changed keys are refused until the user trusts them.
        tracing::warn!(
            event = "ssh_host_key_untrusted",
            server = %ssh.server,
            fingerprint = %fingerprint,
            changed = ssh.host_fingerprint.is_some(),
            "SSH host key is not trusted"
        );
        self.connector
            .stats
            .set_host_key_prompt(Some(HostKeyPrompt {
                server: format!("{}:{}", ssh.server, ssh.port),
                fingerprint,
                previous: ssh.host_fingerprint.clone(),
            }));
        Ok(false)
    }
}

#[cfg(test)]
mod tests;
