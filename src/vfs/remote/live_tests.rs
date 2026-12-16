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

/// Deleting a folder over SFTP or SCP that holds a link to another folder
/// removes the link, never the files in the folder it points to.
#[tokio::test]
#[ignore]
async fn live_delete_leaves_a_linked_directory_alone() {
    for protocol in [Protocol::Sftp, Protocol::Scp] {
        let Some((fs, dir)) = session(protocol, "linkdel").await else {
            return;
        };
        // The fixture is built over SFTP (SCP cannot make links); paths are
        // the same server paths either way.
        let (maker, _) = session(Protocol::Sftp, "linkdel-maker").await.unwrap();
        let on = |p: &VfsPath| VfsPath { scheme: "sftp-live".into(), ..p.clone() };
        let keep = dir.join("keep");
        fs.mkdir(&keep).await.unwrap();
        write(&fs, &keep.join("precious.txt"), b"keep me", false).await;
        let doomed = dir.join("doomed");
        fs.mkdir(&doomed).await.unwrap();
        write(&fs, &doomed.join("junk.txt"), b"junk", false).await;
        let link = doomed.join("to_keep");
        maker.symlink(&keep.posix_path(), &on(&link)).await.expect("symlink");

        // The link is seen as a link, pointing where it was told to.
        let st = fs.stat(&link).await.expect("stat the link");
        assert_eq!(st.kind, crate::vfs::VfsKind::Symlink, "{protocol:?}");
        if protocol == Protocol::Sftp {
            assert!(st.symlink_dir, "{protocol:?}: points at a directory");
            assert_eq!(st.symlink_target.as_deref(), Some(keep.posix_path().as_str()));
        }

        let (tx, _rx) = crate::util::async_bridge::channel();
        let (_reply_tx, reply_rx) = tokio::sync::mpsc::channel(1);
        let req = crate::ops::OpRequest {
            kind: crate::ops::OpKind::Delete,
            src_fs: fs.clone(),
            sources: vec![doomed.clone()],
            dst_fs: None,
            dst_dir: None,
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let outcome =
            crate::ops::engine::run(1, req, tx, crate::ops::CancelToken::new(), reply_rx).await;
        assert!(
            matches!(outcome, crate::ops::progress::TaskOutcome::Done),
            "{protocol:?}: {outcome:?}"
        );
        assert!(fs.stat(&doomed).await.is_err(), "{protocol:?}: deleted");
        assert_eq!(read(&fs, &keep.join("precious.txt")).await, b"keep me", "{protocol:?}");

        let _ = fs.remove_file(&keep.join("precious.txt")).await;
        let _ = fs.remove_dir(&keep).await;
        let _ = fs.remove_dir(&dir).await;
    }
}

/// Overwriting a remote file goes through a temporary file and a rename —
/// which OpenSSH refuses over an existing file, so the fallback (remove, then
/// rename) has to work — and leaves no temporary file behind.
#[tokio::test]
#[ignore]
async fn live_overwrite_replaces_the_remote_file() {
    for protocol in [Protocol::Sftp, Protocol::Scp] {
        let Some((fs, dir)) = session(protocol, "overwrite").await else {
            return;
        };
        write(&fs, &dir.join("f.txt"), b"old remote contents", false).await;
        let local = crate::util::temp::rc_temp_path("live-overwrite");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("f.txt"), b"new").unwrap();

        let (tx, _rx) = crate::util::async_bridge::channel();
        let (_reply_tx, reply_rx) = tokio::sync::mpsc::channel(1);
        let local_fs: Arc<dyn Vfs> = Arc::new(crate::vfs::local::LocalFs::new());
        let req = crate::ops::OpRequest {
            kind: crate::ops::OpKind::Copy,
            src_fs: local_fs,
            sources: vec![VfsPath::local(local.join("f.txt"))],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(dir.clone()),
            dst_name: None,
            overwrite_all: true,
            steps: Vec::new(),
        };
        let outcome =
            crate::ops::engine::run(1, req, tx, crate::ops::CancelToken::new(), reply_rx).await;
        assert!(
            matches!(outcome, crate::ops::progress::TaskOutcome::Done),
            "{protocol:?}: {outcome:?}"
        );
        assert_eq!(read(&fs, &dir.join("f.txt")).await, b"new", "{protocol:?}");
        let names: Vec<String> =
            fs.read_dir(&dir).await.unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["f.txt"], "{protocol:?}: no temporary file left");

        let _ = fs.remove_file(&dir.join("f.txt")).await;
        let _ = fs.remove_dir(&dir).await;
        let _ = std::fs::remove_dir_all(&local);
    }
}
