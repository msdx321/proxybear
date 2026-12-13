use std::{path::Path, sync::Arc, time::Instant};

use anyhow::Result;
use russh::keys::{
    PrivateKey, load_secret_key,
    ssh_key::{Cipher, Kdf, LineEnding, private::Ed25519Keypair},
};
use tokio::task::JoinSet;

use super::Connector;
use crate::{
    app::stats::ProxyStats,
    config::{AuthMethod, DEFAULT_POOL_SIZE, MAX_POOL_SIZE, SshConnectConfig},
};

fn connector(path: &Path, password: &str) -> Arc<Connector> {
    Arc::new(Connector::new(
        SshConnectConfig {
            server: "localhost".into(),
            username: "tester".into(),
            port: 22,
            auth_method: AuthMethod::Key,
            key_path: path.display().to_string(),
            key_password: password.into(),
            ssh_password: String::new(),
            host_fingerprint: None,
        },
        Arc::new(ProxyStats::default()),
    ))
}

#[tokio::test]
async fn failed_load_can_retry_and_success_is_shared() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("id_ed25519");
    let connector = connector(&path, "");
    assert!(connector.load_private_key().await.is_err());

    let key = PrivateKey::from(Ed25519Keypair::from_seed(&[0x42; 32]));
    key.write_openssh_file(&path, LineEnding::LF)?;
    let first = connector.load_private_key().await?;
    let second = connector.load_private_key().await?;
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.public_key(), key.public_key());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run in release mode with --ignored --nocapture"]
async fn private_key_per_session_vs_shared() -> Result<()> {
    const PASSWORD: &str = "test";
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("id_ed25519");
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&[0x42; 32]));
    key.encrypt_with(
        Cipher::Aes256Ctr,
        Kdf::Bcrypt {
            salt: vec![0x5a; 16],
            rounds: 32,
        },
        0x1234_5678,
        PASSWORD,
    )?
    .write_openssh_file(&path, LineEnding::LF)?;

    for sessions in [DEFAULT_POOL_SIZE, MAX_POOL_SIZE] {
        for shared in [false, true] {
            let connector = connector(&path, PASSWORD);
            let mut tasks = JoinSet::new();
            let start = Instant::now();
            for _ in 0..sessions {
                let connector = Arc::clone(&connector);
                tasks.spawn(async move {
                    if shared {
                        connector.load_private_key().await
                    } else {
                        // The original code decoded one key per session on a runtime worker.
                        Ok(Arc::new(load_secret_key(
                            &connector.ssh.key_path,
                            Some(PASSWORD),
                        )?))
                    }
                });
            }
            let keys = tasks
                .join_all()
                .await
                .into_iter()
                .collect::<Result<Vec<_>>>()?;
            let elapsed = start.elapsed();
            assert!(keys.iter().all(|k| k.public_key() == key.public_key()));
            if shared {
                assert!(keys.iter().all(|k| Arc::ptr_eq(&keys[0], k)));
            }
            println!("{sessions} sessions, shared={shared}, elapsed={elapsed:?}");
        }
    }
    Ok(())
}
