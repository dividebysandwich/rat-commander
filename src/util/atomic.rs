//! Replacing a file's contents so that a failure part way leaves the old
//! contents, not a truncated or empty file.
//!
//! The new contents go into a temporary file beside the target first; only
//! once they are completely written and synced is it renamed over the target,
//! which swaps the whole file in one step. Until then the old file is
//! untouched, so a full disk, a quota, an I/O error or a crash costs nothing.
//!
//! A rename makes a new file, though, which is not always what an in-place
//! write would have left. So the file is written in place, as before, wherever
//! replacing it would change what it is: when it is not a regular file, when
//! other hard links share it (they would keep the old contents), when its
//! owner cannot be given to the new file, or when the folder does not allow a
//! new file to be made in it. Permissions and owner are copied over; extended
//! attributes and ACLs are not.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Replace the contents of `path` with `data` (creating it if missing). A
/// symlink is followed: the file it points to gets the new contents, and the
/// link stays a link.
pub fn replace_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let target = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => resolve_dangling(path),
        Err(e) => return Err(e),
    };
    let meta = match std::fs::metadata(&target) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(m) = &meta
        && (!m.is_file() || shared(m))
    {
        return write_in_place(&target, data);
    }
    let Some((temp, mut file)) = make_temp(&target) else {
        return write_in_place(&target, data);
    };
    let written = (|| -> io::Result<bool> {
        file.write_all(data)?;
        if let Some(m) = &meta {
            file.set_permissions(m.permissions())?;
            if !take_owner(&file, m) {
                return Ok(false);
            }
        }
        file.sync_all()?;
        Ok(true)
    })();
    drop(file);
    match written {
        Ok(true) => {}
        // The owner could not be kept: a rename would hand the file to us.
        Ok(false) => {
            let _ = std::fs::remove_file(&temp);
            return write_in_place(&target, data);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
    }
    if let Err(e) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    // Make the rename itself durable (best-effort; not every platform can).
    if let Some(dir) = target.parent()
        && let Ok(d) = File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

/// A path that does not exist, with a dangling symlink at it followed to where
/// it points (so saving through it creates the file there, as a plain write
/// would, rather than replacing the link).
fn resolve_dangling(path: &Path) -> PathBuf {
    match std::fs::read_link(path) {
        Ok(to) if to.is_absolute() => to,
        Ok(to) => path.parent().map_or(to.clone(), |p| p.join(&to)),
        Err(_) => path.to_path_buf(),
    }
}

/// The old way: truncate and write. Used where replacing would change what the
/// file is; synced, so at least a success means the data is on disk.
fn write_in_place(target: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create(true).truncate(true).open(target)?;
    f.write_all(data)?;
    f.sync_all()
}

/// A fresh, hidden temporary file beside `target`, or `None` when the folder
/// will not take one (the file itself may still be writable).
fn make_temp(target: &Path) -> Option<(PathBuf, File)> {
    let dir = target.parent()?;
    let name = target.file_name()?.to_string_lossy();
    for n in 0..100 {
        let temp = dir.join(format!(".{name}.rc-save-{}-{n}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(f) => return Some((temp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Whether other hard links share this file.
#[cfg(unix)]
fn shared(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.nlink() > 1
}

#[cfg(not(unix))]
fn shared(_: &std::fs::Metadata) -> bool {
    false
}

/// Give the new file the old one's owner and group; `false` when that is not
/// allowed (another user's file, writable through its group or by root's
/// grace), in which case replacing it would change who owns it.
#[cfg(unix)]
fn take_owner(file: &File, old: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(new) = file.metadata() else {
        return false;
    };
    if new.uid() == old.uid() && new.gid() == old.gid() {
        return true;
    }
    std::os::unix::fs::fchown(file, Some(old.uid()), Some(old.gid())).is_ok()
}

#[cfg(not(unix))]
fn take_owner(_: &File, _: &std::fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = crate::util::temp::rc_temp_path(tag);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".rc-save-"))
            .collect()
    }

    #[test]
    fn replaces_and_creates_files_leaving_no_temporary_behind() {
        let dir = scratch("atomic-basic");
        let f = dir.join("a.txt");
        replace_file(&f, b"first").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"first");
        replace_file(&f, b"second, longer").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"second, longer");
        assert!(leftovers(&dir).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn keeps_permissions_and_writes_through_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("atomic-meta");
        let f = dir.join("script.sh");
        std::fs::write(&f, b"old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o750)).unwrap();
        let link = dir.join("link.sh");
        std::os::unix::fs::symlink(&f, &link).unwrap();

        replace_file(&link, b"new").unwrap();
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink(), "still a link");
        assert_eq!(std::fs::read(&f).unwrap(), b"new", "its target was updated");
        let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
        assert!(leftovers(&dir).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_file_is_written_in_place() {
        use std::os::unix::fs::MetadataExt;
        let dir = scratch("atomic-hard");
        let f = dir.join("a.txt");
        std::fs::write(&f, b"old").unwrap();
        std::fs::hard_link(&f, dir.join("b.txt")).unwrap();
        let inode = std::fs::metadata(&f).unwrap().ino();
        replace_file(&f, b"new").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().ino(), inode, "the same file");
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"new", "both names see it");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_refuses_new_files_still_gets_its_file_written() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::Uid::effective().is_root() {
            return;
        }
        let dir = scratch("atomic-ro");
        let f = dir.join("a.txt");
        std::fs::write(&f, b"old").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = replace_file(&f, b"new");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).ok();
    }
}
