//! Tests against a real SSH server, run only on request:
//!
//! ```sh
//! RC_SSH_TEST=127.0.0.1:22222:/path/to/client_key cargo test --bin rc live_ -- --ignored
//! ```
//!
//! `RC_SSH_TEST` names `host:port:key_file` for an OpenSSH server that lets the
//! current user in with that key (a throwaway user-level `sshd` on a high port
//! does). Each test works in its own fresh directory under `/tmp` on the
//! server. Without the variable the tests pass without doing anything.

use super::{Protocol, RemoteCreds, connect};
use crate::vfs::{Vfs, VfsPath, WriteMeta};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A connection over `protocol` plus a fresh scratch directory on the server,
/// or `None` when `RC_SSH_TEST` is not set.
async fn session(protocol: Protocol, tag: &str) -> Option<(Arc<dyn Vfs>, VfsPath)> {
    let spec = std::env::var("RC_SSH_TEST").ok()?;
    let mut parts = spec.splitn(3, ':');
    let (host, port, key) = (parts.next()?, parts.next()?, parts.next()?);
    let creds = RemoteCreds {
        protocol,
        host: host.into(),
        port: port.parse().ok()?,
        user: std::env::var("USER").unwrap_or_default(),
        password: String::new(),
        path: String::new(),
        passive: false,
        key_file: key.into(),
        key_passphrase: String::new(),
    };
    let conn = connect(&creds).await.expect("connects");
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let scheme = format!("{}-live", protocol.scheme_prefix());
    let dir =
        VfsPath { scheme, path: format!("/tmp/rc-live-{tag}-{nanos}").into(), container: None };
    conn.backend.mkdir(&dir).await.expect("scratch dir");
    Some((conn.backend, dir))
}

async fn write(fs: &Arc<dyn Vfs>, path: &VfsPath, data: &[u8], append: bool) {
    let meta = WriteMeta { append, ..Default::default() };
    let mut w = fs.open_write(path, meta).await.expect("open_write");
    w.write_all(data).await.unwrap();
    w.shutdown().await.unwrap();
}

async fn read(fs: &Arc<dyn Vfs>, path: &VfsPath) -> Vec<u8> {
    let mut r = fs.open_read(path).await.expect("open_read");
    let mut out = Vec::new();
    r.read_to_end(&mut out).await.unwrap();
    out
}

#[tokio::test]
#[ignore]
async fn live_append_adds_to_the_end_over_sftp_and_scp() {
    for protocol in [Protocol::Sftp, Protocol::Scp] {
        let Some((fs, dir)) = session(protocol, "append").await else {
            return;
        };
        let file = dir.join("log.txt");
        write(&fs, &file, b"first\n", false).await;
        write(&fs, &file, b"second\n", true).await;
        assert_eq!(read(&fs, &file).await, b"first\nsecond\n", "{protocol:?}");
        // A plain write still replaces.
        write(&fs, &file, b"new\n", false).await;
        assert_eq!(read(&fs, &file).await, b"new\n", "{protocol:?}");
        let _ = fs.remove_file(&file).await;
        let _ = fs.remove_dir(&dir).await;
    }
}
