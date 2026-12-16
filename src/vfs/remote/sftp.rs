//! SFTP backend over russh + russh-sftp.

use super::{Connection, RemoteCreds, SshSession, ssh_connect};
use crate::util::{Error, Result};
use crate::vfs::{BoxRead, BoxWrite, Capabilities, Vfs, VfsEntry, VfsKind, VfsPath, WriteMeta};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags};
use std::time::{Duration, UNIX_EPOCH};

pub struct SftpFs {
    /// Kept alive so the SSH connection task keeps running; also used to open an
    /// interactive shell channel (`Ctrl-O` on an SFTP panel).
    handle: SshSession,
    sftp: SftpSession,
}

/// Connect, open the sftp subsystem, and resolve the initial directory.
pub async fn connect(creds: &RemoteCreds) -> Result<Connection> {
    let handle = ssh_connect(creds).await?;
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| Error::other(format!("channel open failed: {e}")))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| Error::other(format!("sftp subsystem failed: {e}")))?;
    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| Error::other(format!("sftp init failed: {e}")))?;

    let root = if creds.path.trim().is_empty() {
        sftp.canonicalize(".").await.unwrap_or_else(|_| "/".to_string())
    } else {
        creds.path.clone()
    };
    let label = format!("sftp://{}@{}", handle.user, creds.host);
    Ok(Connection { backend: std::sync::Arc::new(SftpFs { handle, sftp }), root, label })
}

fn path_str(p: &VfsPath) -> String {
    p.posix_path()
}

fn kind_of(ft: FileType) -> VfsKind {
    if ft.is_dir() {
        VfsKind::Dir
    } else if ft.is_symlink() {
        VfsKind::Symlink
    } else {
        VfsKind::File
    }
}

fn entry_from(name: String, kind: VfsKind, m: &FileAttributes) -> VfsEntry {
    let mtime = m.mtime.map(|t| UNIX_EPOCH + Duration::from_secs(t as u64));
    let atime = m.atime.map(|t| UNIX_EPOCH + Duration::from_secs(t as u64));
    VfsEntry {
        name,
        kind,
        size: m.size.unwrap_or(0),
        mtime,
        atime,
        ctime: None,
        btime: None,
        inode: None,
        mode: m.permissions,
        uid: m.uid,
        gid: m.gid,
        symlink_target: None,
        symlink_broken: false,
        symlink_dir: false,
    }
}

#[async_trait::async_trait]
impl Vfs for SftpFs {
    async fn open_shell(&self, rows: u16, cols: u16) -> Result<super::RemoteShellChannel> {
        super::open_shell_channel(&self.handle, rows, cols).await
    }

    fn scheme(&self) -> &str {
        "sftp"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            writable: true,
            permissions: true,
            ownership: false,
            symlinks: true,
            random_access: true,
            inode: false,
            server_rename: true,
            atomic_write: false,
        }
    }

    async fn read_dir(&self, dir: &VfsPath) -> Result<Vec<VfsEntry>> {
        let rd =
            self.sftp.read_dir(path_str(dir)).await.map_err(|e| Error::other(e.to_string()))?;
        let mut out = Vec::new();
        for entry in rd {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let kind = kind_of(entry.file_type());
            out.push(entry_from(name, kind, &entry.metadata()));
        }
        Ok(out)
    }

    /// The entry itself, not what a symlink points at (LSTAT, like the local
    /// backend's `symlink_metadata`): a delete or copy must treat a link as a
    /// link, never walk into the directory it points to. For a link, its target
    /// and whether that is a directory (or missing) are filled in as well.
    async fn stat(&self, path: &VfsPath) -> Result<VfsEntry> {
        let p = path_str(path);
        let m = self.sftp.symlink_metadata(&p).await.map_err(|e| Error::other(e.to_string()))?;
        let kind = kind_of(m.file_type());
        let mut entry = entry_from(path.file_name(), kind, &m);
        if kind == VfsKind::Symlink {
            entry.symlink_target = self.sftp.read_link(&p).await.ok();
            match self.sftp.metadata(&p).await {
                Ok(target) => entry.symlink_dir = target.file_type().is_dir(),
                Err(_) => entry.symlink_broken = true,
            }
        }
        Ok(entry)
    }

    async fn open_read(&self, path: &VfsPath) -> Result<BoxRead> {
        let f = self.sftp.open(path_str(path)).await.map_err(|e| Error::other(e.to_string()))?;
        Ok(Box::new(f))
    }

    async fn open_write(&self, path: &VfsPath, meta: WriteMeta) -> Result<BoxWrite> {
        if !meta.append {
            let f =
                self.sftp.create(path_str(path)).await.map_err(|e| Error::other(e.to_string()))?;
            return Ok(Box::new(f));
        }
        // Appending: open without truncating, and start writing at the end. The
        // client tracks its own write offset, so the seek is what puts the bytes
        // after the existing ones (a server honouring APPEND would anyway).
        use tokio::io::AsyncSeekExt;
        let flags = OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::APPEND;
        let mut f = self
            .sftp
            .open_with_flags(path_str(path), flags)
            .await
            .map_err(|e| Error::other(e.to_string()))?;
        f.seek(std::io::SeekFrom::End(0)).await?;
        Ok(Box::new(f))
    }

    async fn mkdir(&self, path: &VfsPath) -> Result<()> {
        self.sftp.create_dir(path_str(path)).await.map_err(|e| Error::other(e.to_string()))
    }

    async fn remove_file(&self, path: &VfsPath) -> Result<()> {
        self.sftp.remove_file(path_str(path)).await.map_err(|e| Error::other(e.to_string()))
    }

    async fn remove_dir(&self, path: &VfsPath) -> Result<()> {
        self.sftp.remove_dir(path_str(path)).await.map_err(|e| Error::other(e.to_string()))
    }

    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<()> {
        self.sftp
            .rename(path_str(from), path_str(to))
            .await
            .map_err(|e| Error::other(e.to_string()))
    }

    async fn set_permissions(&self, path: &VfsPath, mode: u32) -> Result<()> {
        let attrs = FileAttributes { permissions: Some(mode), ..Default::default() };
        self.sftp.set_metadata(path_str(path), attrs).await.map_err(|e| Error::other(e.to_string()))
    }

    async fn set_mtime(&self, path: &VfsPath, mtime: std::time::SystemTime) -> Result<()> {
        // SFTP stores whole seconds since the epoch. `atime` must be set with it
        // (the protocol's ACMODTIME flag covers both), so mirror the value.
        let secs = mtime
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| Error::other(e.to_string()))?
            .as_secs() as u32;
        let attrs = FileAttributes { mtime: Some(secs), atime: Some(secs), ..Default::default() };
        self.sftp.set_metadata(path_str(path), attrs).await.map_err(|e| Error::other(e.to_string()))
    }

    /// OpenSSH's sftp-server reads SSH_FXP_SYMLINK's two paths the other way
    /// round from the protocol draft (target first, then the link — see the
    /// "SSH_FXP_SYMLINK" note in OpenSSH's PROTOCOL file), and as nearly every
    /// SFTP server is OpenSSH, clients (paramiko and others) send them in its
    /// order. Sent in the draft's order, the server tries to create the link
    /// at the *target's* path: it fails when that exists, and leaves a stray
    /// link elsewhere when it does not.
    async fn symlink(&self, target: &str, link: &VfsPath) -> Result<()> {
        self.sftp.symlink(target, path_str(link)).await.map_err(|e| Error::other(e.to_string()))
    }

    async fn read_link(&self, path: &VfsPath) -> Result<String> {
        self.sftp
            .read_link(path_str(path))
            .await
            .map(|p| p.to_string())
            .map_err(|e| Error::other(e.to_string()))
    }
}
