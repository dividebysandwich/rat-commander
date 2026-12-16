//! Writing a raw disk image to a block device ("flashing"), with byte-accurate
//! progress, time estimation, and cancellation.
//!
//! The image bytes are streamed straight through — no decompression — so this is
//! for raw images (`.iso`, `.img`, …). The device I/O is done in Rust (no
//! external `dd`), so it works anywhere the device can be opened. When already
//! root we write the device directly; otherwise we re-run ourselves under
//! `sudo` as a tiny privileged writer (`rc --flash-write <device>`) and pipe the
//! image to it — still our own code doing the writing — counting the bytes we
//! feed it for the progress bar.

use crate::app::event::AppEvent;
use crate::ops::CancelToken;
use crate::ops::progress::{ProgressUpdate, TaskId, TaskOutcome};
use crate::util::async_bridge::AppSender;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};

/// File-name extensions treated as raw, flashable disk images.
pub const IMAGE_EXTENSIONS: &[&str] =
    &["iso", "img", "raw", "bin", "dd", "image", "wic", "hddimg", "sdcard"];

/// The default file-browser filter offered for picking an image.
pub const DEFAULT_IMAGE_FILTER: &str = "*.iso *.img *.raw *.bin *.dd *.wic *.hddimg";

/// Whether `name` looks like a flashable image by its extension.
pub fn is_image_file(name: &str) -> bool {
    name.rsplit('.')
        .next()
        .filter(|_| name.contains('.'))
        .map(|ext| {
            let ext = ext.to_ascii_lowercase();
            IMAGE_EXTENSIONS.contains(&ext.as_str())
        })
        .unwrap_or(false)
}

/// A candidate target for flashing (a whole disk or a partition).
#[derive(Debug, Clone, Default)]
pub struct FlashTarget {
    /// Device node, e.g. `/dev/sdb`.
    pub dev: String,
    /// Size in bytes.
    pub size: u64,
    /// Whether the backing disk is removable.
    pub removable: bool,
    /// Model name (for the confirmation message).
    pub model: String,
    /// Why it is busy, if it is (see [`crate::mount::BlockDevice::in_use`]).
    pub in_use: Option<String>,
}

impl FlashTarget {
    pub fn from_device(d: &crate::mount::BlockDevice) -> Self {
        FlashTarget {
            dev: d.dev.clone(),
            size: d.size,
            removable: d.removable,
            model: d.model.clone(),
            in_use: d.in_use.clone(),
        }
    }

    /// A short human description: the device node, with its model and size
    /// when known — enough to tell one disk from another before erasing it.
    pub fn describe(&self) -> String {
        let size = crate::ui::dialog::widgets::human_size(self.size);
        if self.model.is_empty() {
            format!("{} ({size})", self.dev)
        } else {
            format!("{} ({}, {size})", self.dev, self.model)
        }
    }
}

/// A fully-specified flash request: which image goes onto which device.
#[derive(Debug, Clone, Default)]
pub struct FlashSpec {
    pub image_path: PathBuf,
    pub image_name: String,
    pub image_size: u64,
    pub target: FlashTarget,
}

/// A request to read a device out to a raw image file.
#[derive(Debug, Clone, Default)]
pub struct ImageSpec {
    /// The device being imaged (`dev`, `size`, …).
    pub source: FlashTarget,
    /// Where the raw image is written.
    pub dest_path: PathBuf,
    /// The destination file name (for messages / progress).
    pub dest_name: String,
}

/// How to run the privileged writer.
#[derive(Debug, Clone)]
pub enum FlashAuth {
    /// Already root — write directly.
    Root,
    /// `sudo` works without a password (cached / NOPASSWD).
    SudoNonInteractive,
    /// Escalate via `sudo`, validating this password first.
    SudoPassword(String),
}

/// Spawn the flash on the tokio runtime. Progress is reported via
/// [`AppEvent::Progress`] and a terminal [`AppEvent::FlashDone`]. The returned
/// token aborts it (killing the writer, leaving the device partially written).
pub fn spawn_flash(id: TaskId, spec: FlashSpec, auth: FlashAuth, tx: AppSender) -> CancelToken {
    let cancel = CancelToken::new();
    let task_cancel = cancel.clone();
    tokio::spawn(async move {
        let outcome = run_flash(id, spec, auth, &tx, task_cancel).await;
        let _ = tx.send(AppEvent::FlashDone { id, outcome }).await;
    });
    cancel
}

const CHUNK: usize = 4 * 1024 * 1024;

/// Hidden CLI flag: `rc --flash-write <device>` copies stdin → device as a
/// privileged helper (invoked through `sudo` when the app isn't root).
pub const FLASH_WRITE_FLAG: &str = "--flash-write";

/// Hidden CLI flag: `rc --image-read <device>` dumps the device to stdout as a
/// privileged helper (invoked through `sudo` when the app isn't root).
pub const IMAGE_READ_FLAG: &str = "--image-read";

async fn run_flash(
    id: TaskId,
    spec: FlashSpec,
    auth: FlashAuth,
    tx: &AppSender,
    cancel: CancelToken,
) -> TaskOutcome {
    // Validate the sudo password up front; the writer then runs `sudo -n`.
    if let FlashAuth::SudoPassword(pw) = &auth
        && let Err(e) = crate::mount::sudo_validate(pw).await
    {
        return TaskOutcome::Failed(format!("authentication failed: {e}"));
    }
    let _ = tx.try_send(progress_event(id, "Flashing", &spec.image_name, spec.image_size, 0)); // show 0%

    match auth {
        // Already privileged: write the device directly from this process.
        FlashAuth::Root => write_direct(id, &spec, tx, cancel).await,
        // Otherwise re-run ourselves under sudo as a privileged writer (still our
        // own code doing the I/O — no `dd`) and read its progress back.
        FlashAuth::SudoNonInteractive | FlashAuth::SudoPassword(_) => {
            write_via_helper(id, &spec, tx, cancel).await
        }
    }
}

/// Copy `image` → `device` in this (privileged) process, off the async runtime.
async fn write_direct(
    id: TaskId,
    spec: &FlashSpec,
    tx: &AppSender,
    cancel: CancelToken,
) -> TaskOutcome {
    let (device, image) = (spec.target.dev.clone(), spec.image_path.clone());
    let name = spec.image_name.clone();
    let total = spec.image_size;
    let tx = tx.clone();
    let dev_msg = device.clone();
    let res = tokio::task::spawn_blocking(move || {
        // Throttle progress events to ~10/s; always send the final 100%.
        let mut last: Option<Instant> = None;
        flash_copy(
            &image,
            &device,
            total,
            |synced| {
                let now = Instant::now();
                if synced >= total
                    || last.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100))
                {
                    last = Some(now);
                    let _ = tx.try_send(progress_event(id, "Flashing", &name, total, synced));
                }
            },
            || cancel.is_cancelled(),
        )
    })
    .await;
    match res {
        Ok(Ok(())) => TaskOutcome::Done,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => TaskOutcome::Cancelled,
        Ok(Err(e)) => {
            let hint = if e.kind() == std::io::ErrorKind::PermissionDenied {
                " (run as root/administrator)"
            } else {
                ""
            };
            TaskOutcome::Failed(format!("writing {dev_msg} failed: {e}{hint}"))
        }
        Err(_) => TaskOutcome::Failed("flash task aborted".to_string()),
    }
}

/// Run a privileged copy of ourselves (`sudo rc --flash-write <device> <image>`)
/// and turn the committed-byte counts it prints into progress events.
async fn write_via_helper(
    id: TaskId,
    spec: &FlashSpec,
    tx: &AppSender,
    cancel: CancelToken,
) -> TaskOutcome {
    use std::process::Stdio;
    use tokio::process::Command;

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return TaskOutcome::Failed(format!("cannot locate the program: {e}")),
    };
    // The privileged helper opens the image itself, so give it an absolute path.
    let image = std::fs::canonicalize(&spec.image_path).unwrap_or_else(|_| spec.image_path.clone());
    let mut child = match Command::new("sudo")
        .arg("-n")
        .arg(&exe)
        .arg(FLASH_WRITE_FLAG)
        .arg(&spec.target.dev)
        .arg(&image)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return TaskOutcome::Failed(format!("cannot start privileged writer: {e}")),
    };

    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    let (total, name) = (spec.image_size, spec.image_name.clone());

    // The helper prints a committed-byte count after each sync; relay it.
    let mut aborted = false;
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(l)) => {
                    if let Ok(n) = l.trim().parse::<u64>() {
                        let _ = tx.try_send(progress_event(id, "Flashing", &name, total, n.min(total)));
                    }
                }
                _ => break, // EOF or read error: the helper has finished
            },
            _ = cancel.cancelled() => {
                aborted = true;
                break;
            }
        }
    }
    if aborted {
        // Closing the progress pipe stops the writer at its next report.
        drop(lines);
        stop_privileged(&mut child).await;
        return TaskOutcome::Cancelled;
    }

    let status = match child.wait().await {
        Ok(s) => s,
        Err(e) => return TaskOutcome::Failed(format!("writer wait failed: {e}")),
    };
    if !status.success() {
        let mut err = String::new();
        let _ = stderr.read_to_string(&mut err).await;
        let err = err.trim().trim_start_matches("[sudo] password for").trim().to_string();
        return TaskOutcome::Failed(if err.is_empty() {
            "privileged writer failed".to_string()
        } else {
            err
        });
    }
    let _ = tx.try_send(progress_event(id, "Flashing", &name, total, total));
    TaskOutcome::Done
}

/// The privileged writer subcommand (`rc --flash-write <device> <image>`): copy
/// the image to the device, printing the committed-byte count after each sync so
/// the parent can show real progress. Returns a process exit code.
pub fn helper_main(device: &str, image: &str) -> i32 {
    let total = std::fs::metadata(image).map(|m| m.len()).unwrap_or(0);
    let res = flash_reporting(Path::new(image), device, total, &mut std::io::stdout().lock());
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("flash-write {device}: {e}");
            1
        }
    }
}

/// An "in use" refusal of a device, worded so the user knows what to do.
fn busy_hint(e: std::io::Error, device: &str) -> std::io::Error {
    #[cfg(unix)]
    let busy = e.raw_os_error() == Some(nix::libc::EBUSY);
    #[cfg(not(unix))]
    let busy = false;
    if busy {
        std::io::Error::other(format!(
            "{device} is in use (mounted, swap, or part of a RAID, LVM or encrypted volume); \
             unmount it first"
        ))
    } else {
        e
    }
}

/// [`flash_copy`], reporting each committed-byte count as a line on `out` — and
/// stopping once a report can no longer be written. That is how an abort
/// reaches a writer running as root: the parent cannot kill a process `sudo`
/// started (a SIGKILL to `sudo` is not passed on), but it can close the pipe
/// this reports into. (A SIGTERM to `sudo` is passed on as well; see
/// [`stop_privileged`].)
fn flash_reporting(
    image: &Path,
    device: &str,
    total: u64,
    out: &mut impl std::io::Write,
) -> std::io::Result<()> {
    let gone = std::cell::Cell::new(false);
    flash_copy(
        image,
        device,
        total,
        |synced| {
            // Flushed so the parent sees each step immediately.
            if writeln!(out, "{synced}").and_then(|_| out.flush()).is_err() {
                gone.set(true);
            }
        },
        || gone.get(),
    )
}

/// Stop a helper started through `sudo`: ask politely first (`sudo` passes a
/// SIGTERM on to the command, which a SIGKILL to `sudo` would not be), and
/// only kill `sudo` itself if that has not ended it within a few seconds.
async fn stop_privileged(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|p| i32::try_from(p).ok()) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGTERM,
        );
    }
    if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}

/// Sync interval: small enough for smooth progress, large enough to avoid
/// hammering devices that dislike frequent cache flushes (~100 steps for big
/// images, at least every chunk for small ones).
fn sync_window(total: u64) -> u64 {
    (total / 100).clamp(CHUNK as u64, 64 * 1024 * 1024)
}

/// Copy `image` to `device`, fsync-ing every [`sync_window`] bytes so progress
/// reflects what is actually on the device (not just what the page cache
/// accepted). `report(committed)` fires after each sync; `cancelled()` aborts.
fn flash_copy(
    image: &Path,
    device: &str,
    total: u64,
    mut report: impl FnMut(u64),
    mut cancelled: impl FnMut() -> bool,
) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut img = std::fs::File::open(image)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    // An exclusive open of a block device fails (EBUSY) while it — or any
    // partition on it — is mounted, used as swap or held by RAID / LVM /
    // dm-crypt: the kernel's own guard against writing under a live
    // filesystem. (On a regular file it does nothing.)
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(nix::fcntl::OFlag::O_EXCL.bits());
    }
    let mut dev = opts.open(device).map_err(|e| busy_hint(e, device))?;
    let window = sync_window(total);
    let mut buf = vec![0u8; CHUNK];
    let (mut written, mut unsynced) = (0u64, 0u64);
    loop {
        if cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "aborted"));
        }
        let n = img.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dev.write_all(&buf[..n])?;
        written += n as u64;
        unsynced += n as u64;
        if unsynced >= window {
            dev.sync_data()?; // block until these bytes are durably on the device
            unsynced = 0;
            report(written);
        }
    }
    dev.flush()?;
    dev.sync_all()?;
    report(written);
    Ok(())
}

// ---------------------------------------------------------------------------
// Reading a device out to a raw image file ("create image")
// ---------------------------------------------------------------------------

/// Spawn the imaging on the tokio runtime. Reports progress via
/// [`AppEvent::Progress`] and a terminal [`AppEvent::ImageDone`]; the returned
/// token aborts it (removing the partial image file).
pub fn spawn_image(id: TaskId, spec: ImageSpec, auth: FlashAuth, tx: AppSender) -> CancelToken {
    let cancel = CancelToken::new();
    let task_cancel = cancel.clone();
    tokio::spawn(async move {
        let outcome = run_image(id, spec, auth, &tx, task_cancel).await;
        let _ = tx.send(AppEvent::ImageDone { id, outcome }).await;
    });
    cancel
}

async fn run_image(
    id: TaskId,
    spec: ImageSpec,
    auth: FlashAuth,
    tx: &AppSender,
    cancel: CancelToken,
) -> TaskOutcome {
    if let FlashAuth::SudoPassword(pw) = &auth
        && let Err(e) = crate::mount::sudo_validate(pw).await
    {
        return TaskOutcome::Failed(format!("authentication failed: {e}"));
    }
    let _ = tx.try_send(progress_event(id, "Imaging", &spec.dest_name, spec.source.size, 0));

    let outcome = match auth {
        FlashAuth::Root => read_direct(id, &spec, tx, cancel).await,
        FlashAuth::SudoNonInteractive | FlashAuth::SudoPassword(_) => {
            read_via_helper(id, &spec, tx, cancel).await
        }
    };
    // A partial / aborted image is useless — clean it up.
    if !matches!(outcome, TaskOutcome::Done) {
        let _ = std::fs::remove_file(&spec.dest_path);
    } else {
        let _ = tx.try_send(progress_event(
            id,
            "Imaging",
            &spec.dest_name,
            spec.source.size,
            spec.source.size,
        ));
    }
    outcome
}

/// Read the device and write the image file in this (privileged) process.
async fn read_direct(
    id: TaskId,
    spec: &ImageSpec,
    tx: &AppSender,
    cancel: CancelToken,
) -> TaskOutcome {
    let device = spec.source.dev.clone();
    let dest = spec.dest_path.clone();
    let name = spec.dest_name.clone();
    let total = spec.source.size;
    let tx = tx.clone();
    let dev_msg = device.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut last: Option<Instant> = None;
        image_copy(
            &device,
            &dest,
            total,
            |done| {
                let now = Instant::now();
                if last.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100)) {
                    last = Some(now);
                    let _ =
                        tx.try_send(progress_event(id, "Imaging", &name, total, done.min(total)));
                }
            },
            || cancel.is_cancelled(),
        )
    })
    .await;
    match res {
        Ok(Ok(())) => TaskOutcome::Done,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => TaskOutcome::Cancelled,
        Ok(Err(e)) => {
            let hint = if e.kind() == std::io::ErrorKind::PermissionDenied {
                " (run as root/administrator)"
            } else {
                ""
            };
            TaskOutcome::Failed(format!("reading {dev_msg} failed: {e}{hint}"))
        }
        Err(_) => TaskOutcome::Failed("image task aborted".to_string()),
    }
}

/// Read a block device and write a raw image file, with periodic progress.
fn image_copy(
    device: &str,
    dest: &Path,
    total: u64,
    mut report: impl FnMut(u64),
    mut cancelled: impl FnMut() -> bool,
) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut dev = std::fs::File::open(device)?;
    let mut out = std::fs::File::create(dest)?;
    let window = sync_window(total);
    let mut buf = vec![0u8; CHUNK];
    let (mut written, mut unsynced) = (0u64, 0u64);
    loop {
        if cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "aborted"));
        }
        let n = dev.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        written += n as u64;
        unsynced += n as u64;
        if unsynced >= window {
            out.sync_data()?;
            unsynced = 0;
            report(written);
        }
    }
    out.flush()?;
    out.sync_all()?;
    report(written);
    Ok(())
}

/// Run `sudo rc --image-read <device>` (dumps the device to its stdout) and copy
/// that stream into the user's image file, counting bytes for progress.
async fn read_via_helper(
    id: TaskId,
    spec: &ImageSpec,
    tx: &AppSender,
    cancel: CancelToken,
) -> TaskOutcome {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return TaskOutcome::Failed(format!("cannot locate the program: {e}")),
    };
    let mut child = match Command::new("sudo")
        .arg("-n")
        .arg(&exe)
        .arg(IMAGE_READ_FLAG)
        .arg(&spec.source.dev)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return TaskOutcome::Failed(format!("cannot start privileged reader: {e}")),
    };
    let mut src = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    // The destination file is created by us (the unprivileged process), so the
    // resulting image is owned by the user, not root.
    let mut out = match tokio::fs::File::create(&spec.dest_path).await {
        Ok(f) => f,
        Err(e) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return TaskOutcome::Failed(format!("cannot create {}: {e}", spec.dest_name));
        }
    };

    let total = spec.source.size;
    let name = spec.dest_name.clone();
    let window = sync_window(total);
    let mut buf = vec![0u8; CHUNK];
    let (mut written, mut unsynced) = (0u64, 0u64);
    let mut last: Option<Instant> = None;
    let mut aborted = false;
    loop {
        tokio::select! {
            r = src.read(&mut buf) => {
                let n = match r {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => { let _ = child.start_kill(); return TaskOutcome::Failed(format!("read error: {e}")); }
                };
                if let Err(e) = out.write_all(&buf[..n]).await {
                    let _ = child.start_kill();
                    return TaskOutcome::Failed(format!("write error: {e}"));
                }
                written += n as u64;
                unsynced += n as u64;
                if unsynced >= window {
                    if let Err(e) = out.sync_data().await {
                        let _ = child.start_kill();
                        return TaskOutcome::Failed(format!("sync error: {e}"));
                    }
                    unsynced = 0;
                    let now = Instant::now();
                    if last.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(100)) {
                        last = Some(now);
                        let _ = tx.try_send(progress_event(id, "Imaging", &name, total, written.min(total)));
                    }
                }
            }
            _ = cancel.cancelled() => {
                aborted = true;
                break;
            }
        }
    }
    if aborted {
        // With its pipe closed the reader stops at its next write.
        drop(src);
        stop_privileged(&mut child).await;
        return TaskOutcome::Cancelled;
    }
    if let Err(e) = out.flush().await {
        return TaskOutcome::Failed(format!("flush error: {e}"));
    }
    if let Err(e) = out.sync_all().await {
        return TaskOutcome::Failed(format!("sync error: {e}"));
    }
    let status = match child.wait().await {
        Ok(s) => s,
        Err(e) => return TaskOutcome::Failed(format!("reader wait failed: {e}")),
    };
    if !status.success() {
        let mut err = String::new();
        let _ = stderr.read_to_string(&mut err).await;
        let err = err.trim().trim_start_matches("[sudo] password for").trim().to_string();
        return TaskOutcome::Failed(if err.is_empty() {
            "privileged reader failed".to_string()
        } else {
            err
        });
    }
    TaskOutcome::Done
}

/// The privileged reader subcommand (`rc --image-read <device>`): dump the whole
/// device to stdout. The parent counts the bytes and writes the file.
pub fn image_helper_main(device: &str) -> i32 {
    use std::io::{Read, Write};
    let mut dev = match std::fs::File::open(device) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("image-read {device}: {e}");
            return 1;
        }
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut buf = vec![0u8; CHUNK];
    loop {
        match dev.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Err(e) = out.write_all(&buf[..n]) {
                    eprintln!("image-read {device}: {e}");
                    return 1;
                }
            }
            Err(e) => {
                eprintln!("image-read {device}: {e}");
                return 1;
            }
        }
    }
    let _ = out.flush();
    0
}

fn progress_event(id: TaskId, verb: &'static str, name: &str, total: u64, done: u64) -> AppEvent {
    AppEvent::Progress(ProgressUpdate {
        id,
        verb,
        current_name: name.to_string(),
        file_done: done,
        file_total: total,
        total_done: done,
        total_total: total,
        files_done: 0,
        files_total: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_image_extensions() {
        for n in ["ubuntu.iso", "RPI.IMG", "disk.raw", "x.bin", "a.dd", "y.wic"] {
            assert!(is_image_file(n), "{n} should be an image");
        }
        for n in ["notes.txt", "archive.zip", "noext", "image", "x.iso.gz"] {
            assert!(!is_image_file(n), "{n} should not be an image");
        }
    }

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rc_{tag}_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn flash_copy_writes_bytes_and_reports_committed_progress() {
        let dir = tmp_dir("flash");
        let img = dir.join("img.bin");
        let target = dir.join("target.bin");
        // Larger than the sync window (4 MiB) so progress arrives in steps.
        let data: Vec<u8> = (0..12_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&img, &data).unwrap();
        // The "device" must already exist (we open it for writing, not create).
        std::fs::write(&target, vec![0u8; data.len()]).unwrap();

        let mut reported = Vec::new();
        flash_copy(
            &img,
            target.to_str().unwrap(),
            data.len() as u64,
            |c| reported.push(c),
            || false,
        )
        .unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), data, "device gets the image bytes");
        assert!(reported.len() >= 3, "progress advances in steps: {reported:?}");
        assert!(reported.windows(2).all(|w| w[0] <= w[1]), "monotonic");
        assert_eq!(*reported.last().unwrap(), data.len() as u64, "final report is 100%");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn flash_copy_aborts_when_cancelled() {
        let dir = tmp_dir("flashc");
        let img = dir.join("img.bin");
        let target = dir.join("target.bin");
        std::fs::write(&img, vec![7u8; 8 * 1024 * 1024]).unwrap();
        std::fs::write(&target, vec![0u8; 8 * 1024 * 1024]).unwrap();

        let err = flash_copy(&img, target.to_str().unwrap(), 8 * 1024 * 1024, |_| {}, || true)
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The root writer stops by itself once the parent stops listening: a
    /// progress report that cannot be written aborts the copy at the next
    /// chunk, instead of the write running on to the end unseen.
    #[test]
    fn the_writer_stops_when_its_progress_pipe_closes() {
        struct ClosedPipe;
        impl std::io::Write for ClosedPipe {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tmp_dir("flashpipe");
        let img = dir.join("img.bin");
        let target = dir.join("target.bin");
        let size = 4 * CHUNK;
        std::fs::write(&img, vec![7u8; size]).unwrap();
        std::fs::write(&target, vec![0u8; size]).unwrap();

        let err = flash_reporting(&img, target.to_str().unwrap(), size as u64, &mut ClosedPipe)
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        let written = std::fs::read(&target).unwrap().iter().filter(|&&b| b == 7).count();
        assert_eq!(written, CHUNK, "stopped after the first reported chunk");

        // With someone listening, it runs to the end, reporting along the way.
        let mut heard = Vec::new();
        flash_reporting(&img, target.to_str().unwrap(), size as u64, &mut heard).unwrap();
        let heard = String::from_utf8(heard).unwrap();
        assert_eq!(heard.lines().last(), Some(size.to_string().as_str()));
        assert!(std::fs::read(&target).unwrap().iter().all(|&b| b == 7));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Stopping a helper asks it to end (SIGTERM, which `sudo` passes on)
    /// rather than waiting out the grace period before a kill.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_helper_ends_it_promptly() {
        let mut child = tokio::process::Command::new("sleep").arg("30").spawn().unwrap();
        let started = Instant::now();
        stop_privileged(&mut child).await;
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        assert!(child.try_wait().unwrap().is_some(), "it has exited");
    }

    #[test]
    fn sync_window_scales_with_size() {
        assert_eq!(sync_window(1_000), CHUNK as u64, "tiny images sync every chunk");
        assert_eq!(
            sync_window(10_000 * 1024 * 1024),
            64 * 1024 * 1024,
            "huge images cap the window"
        );
    }

    #[test]
    fn image_copy_dumps_device_to_file_with_progress() {
        let dir = tmp_dir("image");
        let device = dir.join("device.bin");
        let dest = dir.join("out.img");
        // Larger than the 4 MiB sync window so progress arrives in steps.
        let data: Vec<u8> = (0..12_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&device, &data).unwrap();

        let mut reported = Vec::new();
        image_copy(
            device.to_str().unwrap(),
            &dest,
            data.len() as u64,
            |c| reported.push(c),
            || false,
        )
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), data, "image file is a copy of the device");
        assert!(reported.len() >= 3, "progress advances in steps: {reported:?}");
        assert!(reported.windows(2).all(|w| w[0] <= w[1]), "monotonic");
        assert_eq!(*reported.last().unwrap(), data.len() as u64, "final report is the full size");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn image_copy_aborts_when_cancelled() {
        let dir = tmp_dir("imagec");
        let device = dir.join("device.bin");
        let dest = dir.join("out.img");
        std::fs::write(&device, vec![9u8; 8 * 1024 * 1024]).unwrap();

        let err = image_copy(device.to_str().unwrap(), &dest, 8 * 1024 * 1024, |_| {}, || true)
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        std::fs::remove_dir_all(&dir).ok();
    }
}
