//! Disk-manager cluster: mount/format/flash/image and privileged commands.

use super::*;

impl AppState {
    /// Open the full-screen process explorer.
    pub(in crate::app::state) fn open_proc_explorer(&mut self) {
        self.procview = Some(ProcView::new());
    }

    // -- Disk manager ------------------------------------------------------

    /// Prompt for the path to mount `device` at (suggesting `/mnt/<name>`).
    pub(in crate::app::state) fn prompt_mount_path(&mut self, device: String) {
        let base = device.rsplit('/').next().unwrap_or("disk");
        let suggest = format!("/mnt/{base}");
        self.dialog = Some(Dialog::Input(InputDialog::new(
            "Mount",
            format!("Mount {device} at:"),
            suggest,
            InputPurpose::MountPath(device),
        )));
    }

    /// Mount `device` at `path` (optionally creating the mount point first),
    /// escalating with sudo when not running as root.
    pub(in crate::app::state) async fn do_mount(
        &mut self,
        device: String,
        path: String,
        create: bool,
    ) {
        let q = crate::mount::shell_quote;
        let cmd = if create {
            format!("mkdir -p {p} && mount {d} {p}", p = q(&path), d = q(&device))
        } else {
            format!("mount {} {}", q(&device), q(&path))
        };
        let busy = format!("Mounting {device}...");
        self.run_privileged(cmd, format!("Mounted {device} at {path}"), busy).await;
    }

    /// Apply a [`MountSignal`] produced by the disk manager (from a key or a
    /// mouse gesture): open the relevant action dialog, unmount, or close.
    pub(in crate::app::state) async fn apply_mount_signal(&mut self, sig: MountSignal) {
        match sig {
            MountSignal::Stay => {}
            MountSignal::Close => self.mountview = None,
            MountSignal::DeviceMenu(d) => {
                self.dialog = Some(Dialog::Confirm(ConfirmDialog::device_menu(&d)));
            }
            MountSignal::MountMenu(mountpoint) => {
                self.dialog = Some(Dialog::Confirm(ConfirmDialog::mount_menu(&mountpoint)));
            }
            MountSignal::Unmount(mountpoint) => self.ask_unmount(mountpoint).await,
        }
    }

    /// Unmount `mountpoint`, prompting for confirmation when enabled. Essential
    /// system mount points always raise a loud red warning, regardless of the
    /// confirmation setting.
    pub(in crate::app::state) async fn ask_unmount(&mut self, mountpoint: String) {
        if crate::mount::is_essential_mount(&mountpoint) {
            self.dialog = Some(Dialog::Confirm(ConfirmDialog::unmount_danger(&mountpoint)));
        } else if self.config.confirm_unmount {
            self.dialog = Some(Dialog::Confirm(ConfirmDialog::unmount(&mountpoint)));
        } else {
            self.do_unmount(mountpoint).await;
        }
    }

    /// Unmount the filesystem at `mountpoint`.
    pub(in crate::app::state) async fn do_unmount(&mut self, mountpoint: String) {
        let cmd = format!("umount {}", crate::mount::shell_quote(&mountpoint));
        let busy = format!("Unmounting {mountpoint}...");
        self.run_privileged(cmd, format!("Unmounted {mountpoint}"), busy).await;
    }

    /// Flush filesystem buffers for `mountpoint` (no privileges needed).
    pub(in crate::app::state) async fn do_sync(&mut self, mountpoint: String) {
        let cmd = format!("sync -f {}", crate::mount::shell_quote(&mountpoint));
        let result = crate::mount::run_shell(&cmd).await;
        self.finish_privileged(result, format!("Synced {mountpoint}"));
    }

    /// Run a confirmed format request (creating the chosen filesystem).
    pub(in crate::app::state) async fn do_format(&mut self, spec: crate::mount::FormatSpec) {
        let ok = format!("Formatted {} as {}", spec.dev, spec.fs.label());
        let busy = format!("Formatting {} as {}...", spec.dev, spec.fs.label());
        let cmd = crate::mount::format_command(&spec);
        self.run_privileged(cmd, ok, busy).await;
    }

    /// Run a privileged `sh -c` command: directly when root, via non-interactive
    /// sudo when possible, otherwise queue it and prompt for a sudo password.
    /// The command runs on a background task (showing `busy` meanwhile) so the
    /// UI keeps redrawing while a slow operation like `mkfs` runs.
    async fn run_privileged(&mut self, cmd: String, ok_msg: String, busy: String) {
        if crate::mount::is_root() {
            self.spawn_privileged(PrivExec::Root(cmd), ok_msg, busy);
        } else if crate::mount::sudo_can_noninteractive().await {
            self.spawn_privileged(PrivExec::SudoNonInteractive(cmd), ok_msg, busy);
        } else {
            // Need a password: stash the command and prompt for it.
            self.pending_sudo = Some(PendingPriv { cmd, ok_msg, busy });
            self.dialog = Some(Dialog::Input(InputDialog::password(
                "Authentication required",
                "Enter sudo password:",
                InputPurpose::SudoPassword,
            )));
        }
    }

    /// Run the queued privileged command with the entered sudo `password`.
    pub(in crate::app::state) async fn run_pending_sudo(&mut self, password: String) {
        let Some(p) = self.pending_sudo.take() else {
            return;
        };
        self.spawn_privileged(PrivExec::SudoPassword(p.cmd, password), p.ok_msg, p.busy);
    }

    /// Show a busy spinner and run a privileged command on a background task,
    /// reporting its result back through [`AppEvent::PrivilegedDone`].
    fn spawn_privileged(&mut self, exec: PrivExec, ok_msg: String, busy: String) {
        self.dialog = Some(Dialog::Busy(BusyDialog::new("Please wait", busy)));
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = match exec {
                PrivExec::Root(cmd) => crate::mount::run_shell(&cmd).await,
                PrivExec::SudoNonInteractive(cmd) => {
                    crate::mount::run_sudo_noninteractive(&cmd).await
                }
                PrivExec::SudoPassword(cmd, pw) => crate::mount::run_sudo_password(&cmd, &pw).await,
            };
            let _ = tx.send(AppEvent::PrivilegedDone { ok_msg, result }).await;
        });
    }

    /// Report the outcome of a privileged op on the mounter's status line and
    /// refresh its lists.
    pub(in crate::app::state) fn finish_privileged(
        &mut self,
        result: Result<(), String>,
        ok_msg: String,
    ) {
        match self.mountview.as_mut() {
            Some(mv) => {
                mv.refresh();
                mv.status = match result {
                    Ok(()) => ok_msg,
                    Err(e) => format!("Error: {e}"),
                };
            }
            None => {
                if let Err(e) = result {
                    self.show_error(e);
                }
            }
        }
    }

    // -- Image flashing ----------------------------------------------------

    /// If the cursor is on a local image file, open the flash device picker and
    /// return `true`; otherwise `false` (so the caller opens it normally).
    #[cfg(target_os = "linux")]
    pub(in crate::app::state) fn try_flash_under_cursor(&mut self) -> bool {
        let p = &self.panels[self.active];
        if p.cwd.scheme != "file" {
            return false;
        }
        let Some(e) = p.current_entry() else {
            return false;
        };
        if e.kind != VfsKind::File || !crate::flash::is_image_file(&e.name) {
            return false;
        }
        let name = e.name.clone();
        let size = e.size;
        let path = p.cwd.path.join(&e.name);
        self.start_flash_from_panel(name, path, size);
        true
    }

    /// Open the flash target picker for an image chosen in a file panel.
    fn start_flash_from_panel(&mut self, name: String, path: PathBuf, size: u64) {
        let devices = crate::mount::list_block_devices(&crate::mount::list_mounts());
        if devices.is_empty() {
            return self.show_error("No block devices available to flash to");
        }
        self.dialog =
            Some(Dialog::FlashTarget(FlashTargetDialog::new(path, name, size, devices, None)));
    }

    /// Open the file browser to pick an image to flash onto `target` (from the
    /// disk manager). Starts in the active panel's directory, or home.
    pub(in crate::app::state) fn open_flash_browser(&mut self, target: crate::flash::FlashTarget) {
        let start = if self.panels[self.active].cwd.scheme == "file" {
            self.panels[self.active].cwd.path.clone()
        } else {
            home_dir()
        };
        self.dialog = Some(Dialog::FileBrowser(FileBrowserDialog::new(target, start)));
    }

    /// An image was picked in the browser: stat it, guard the size, and proceed
    /// to the confirmation flow (red warning first for non-removable targets).
    pub(in crate::app::state) fn flash_picked_image(
        &mut self,
        path: PathBuf,
        target: crate::flash::FlashTarget,
    ) {
        let size = match std::fs::metadata(&path) {
            Ok(m) => m.len(),
            Err(e) => return self.show_error(format!("Cannot read image: {e}")),
        };
        if size == 0 {
            return self.show_error("The chosen image is empty");
        }
        if target.size < size {
            return self.show_error(format!("Device {} is too small for this image", target.dev));
        }
        if let Some(why) = &target.in_use {
            return self.show_error(format!("Cannot flash {}: it is {why}", target.dev));
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let spec = crate::flash::FlashSpec {
            image_path: path,
            image_name: name,
            image_size: size,
            target,
        };
        self.dialog = Some(Dialog::Confirm(if spec.target.removable {
            ConfirmDialog::flash_confirm(spec)
        } else {
            ConfirmDialog::flash_danger(spec)
        }));
    }

    /// Determine privileges, then start (or queue, pending a password) a flash.
    pub(in crate::app::state) async fn start_flash(&mut self, spec: crate::flash::FlashSpec) {
        // Re-check the size guard in case the device list was stale.
        if spec.target.size < spec.image_size {
            return self
                .show_error(format!("Device {} is too small for this image", spec.target.dev));
        }
        // And whether it went into use since it was picked.
        let devices = crate::mount::list_block_devices(&crate::mount::list_mounts());
        if let Some(why) =
            devices.iter().find(|d| d.dev == spec.target.dev).and_then(|d| d.in_use.as_ref())
        {
            return self.show_error(format!("Cannot flash {}: it is {why}", spec.target.dev));
        }
        if crate::mount::is_root() {
            self.begin_flash(spec, crate::flash::FlashAuth::Root);
        } else if crate::mount::sudo_can_noninteractive().await {
            self.begin_flash(spec, crate::flash::FlashAuth::SudoNonInteractive);
        } else {
            self.pending_flash = Some(spec);
            self.dialog = Some(Dialog::Input(InputDialog::password(
                "Authentication required",
                "Enter sudo password:",
                InputPurpose::FlashPassword,
            )));
        }
    }

    /// Spawn the flash task and show its progress dialog.
    pub(in crate::app::state) fn begin_flash(
        &mut self,
        spec: crate::flash::FlashSpec,
        auth: crate::flash::FlashAuth,
    ) {
        let id = self.next_task_id;
        self.next_task_id += 1;
        let cancel = crate::flash::spawn_flash(id, spec, auth, self.tx.clone());
        self.flash_tasks.insert(id, cancel);
        self.dialog = Some(Dialog::Progress(ProgressDialog::new(id, "Flashing")));
    }

    /// Open the "save image" browser for reading `target` out to a file. Starts
    /// in the active panel's directory, or home.
    pub(in crate::app::state) fn open_image_browser(&mut self, target: crate::flash::FlashTarget) {
        let start = if self.panels[self.active].cwd.scheme == "file" {
            self.panels[self.active].cwd.path.clone()
        } else {
            home_dir()
        };
        self.dialog = Some(Dialog::ImageSave(ImageSaveDialog::new(target, start)));
    }

    /// Determine privileges, then start (or queue, pending a password) imaging.
    pub(in crate::app::state) async fn start_image(&mut self, spec: crate::flash::ImageSpec) {
        if crate::mount::is_root() {
            self.begin_image(spec, crate::flash::FlashAuth::Root);
        } else if crate::mount::sudo_can_noninteractive().await {
            self.begin_image(spec, crate::flash::FlashAuth::SudoNonInteractive);
        } else {
            self.pending_image = Some(spec);
            self.dialog = Some(Dialog::Input(InputDialog::password(
                "Authentication required",
                "Enter sudo password:",
                InputPurpose::ImagePassword,
            )));
        }
    }

    /// Spawn the imaging task and show its progress dialog.
    pub(in crate::app::state) fn begin_image(
        &mut self,
        spec: crate::flash::ImageSpec,
        auth: crate::flash::FlashAuth,
    ) {
        let id = self.next_task_id;
        self.next_task_id += 1;
        let cancel = crate::flash::spawn_image(id, spec, auth, self.tx.clone());
        self.flash_tasks.insert(id, cancel);
        self.dialog = Some(Dialog::Progress(ProgressDialog::new(id, "Imaging")));
    }

    /// Apply a [`DiskSignal`] from the disk explorer (shared by the key and mouse
    /// handlers): close, rescan the current directory, or leave the explorer and
    /// point the active panel at a chosen directory.
    pub(in crate::app::state) async fn apply_disk_signal(&mut self, sig: DiskSignal) {
        match sig {
            DiskSignal::Stay => {}
            DiskSignal::Close => self.diskview = None,
            // Navigation, not a rescan: the crawler is re-pointed, and any
            // subtree it already finished is reused as-is.
            DiskSignal::Rescan => {
                if let Some(dv) = self.diskview.as_mut() {
                    dv.synced_at = u64::MAX;
                    let cwd = dv.cwd.clone();
                    self.size_focus(&cwd);
                    self.sizes_focus = Some(cwd);
                    self.refresh_size_views();
                }
            }
            DiskSignal::GoTo(path) => {
                self.diskview = None;
                let backend = self.registry.local();
                self.active_panel().try_enter(VfsPath::local(path), backend, None).await;
            }
            DiskSignal::DeleteFile { path, label } => {
                if self.config.confirm_delete {
                    let trash = self.config.use_trash && crate::trash::is_available();
                    self.dialog =
                        Some(Dialog::Confirm(ConfirmDialog::delete_disk_file(&label, path, trash)));
                } else {
                    self.delete_disk_file(path);
                }
            }
        }
    }

    /// Delete one file the disk explorer's cursor picked out of a box, then fold
    /// the loss into the treemap in place — the box shrinks and the file drops
    /// off its list immediately, without re-walking the whole subtree.
    ///
    /// With the trash turned on (the default) the file goes to the trash, as an
    /// F8 in the panels would send it — never straight to oblivion behind the
    /// user's back.
    pub(in crate::app::state) fn delete_disk_file(&mut self, path: PathBuf) {
        let size = std::fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0);
        if self.config.use_trash && crate::trash::is_available() {
            match crate::trash::reserve(&path) {
                Ok(plan) if plan.same_device => {
                    if let Err(e) = std::fs::rename(&path, &plan.dest) {
                        crate::trash::rollback(&plan);
                        return self.show_error(format!(
                            "Cannot move {} to the trash: {e}",
                            path.display()
                        ));
                    }
                }
                // On another filesystem than the trash, the file has to be
                // copied there: a transfer of its own, with progress and Abort.
                Ok(plan) => {
                    crate::trash::rollback(&plan);
                    self.start_op(OpKind::Trash, vec![VfsPath::local(&path)], None, None, None);
                }
                Err(e) => {
                    return self
                        .show_error(format!("Cannot move {} to the trash: {e}", path.display()));
                }
            }
        } else if let Err(e) = std::fs::remove_file(&path) {
            return self.show_error(format!("Cannot delete {}: {e}", path.display()));
        }
        if let Some(dv) = self.diskview.as_mut() {
            dv.note_file_deleted(&path);
        }
        // The shared size cache forgets it too, or a crawl still running would
        // put it back on the next refresh.
        if let Some(crawler) = self.sizes.as_ref() {
            crawler.with_tree_mut(|t| t.forget_file(&path, size));
        }
    }

    /// Open the full-screen disk-usage explorer at the active panel's directory.
    pub(in crate::app::state) fn open_disk_explorer(&mut self) {
        let p = &self.panels[self.active];
        let cwd = if p.cwd.scheme == "file" {
            p.cwd.path.clone()
        } else {
            std::env::current_dir().unwrap_or_else(|_| home_dir())
        };
        self.size_focus(&cwd);
        self.diskview = Some(DiskView::new(cwd));
    }

    /// Kill a process (from the explorer), then refresh the listing.
    pub(in crate::app::state) fn kill_process(&mut self, pid: i32, force: bool) {
        let failure = signal_process(pid, force).err();
        if let Some(pv) = self.procview.as_mut() {
            pv.refresh();
        }
        // The network explorer, if open, re-scans so the killed process's sockets
        // drop out of the lists.
        if self.netview.is_some() {
            self.start_network_scan();
        }
        // Said last, so it stays on top of the refreshed views: a refused or
        // pointless kill must not look like one that worked.
        if let Some(why) = failure {
            self.show_error(why);
        }
    }
}

/// Send a process the terminate (or, with `force`, kill) signal. The error is
/// the message to show: no permission, no such process, or a pid that would
/// signal more than one process.
fn signal_process(pid: i32, force: bool) -> Result<(), String> {
    // 0 is this process's own group and -1 every process the user owns; and
    // killing rc itself from its own process list is never what was meant.
    if pid <= 0 || pid as u32 == std::process::id() {
        return Err(format!("Process {pid} cannot be killed from here"));
    }
    #[cfg(unix)]
    {
        // On Unix we keep the SIGTERM/SIGKILL distinction (graceful vs force).
        use nix::errno::Errno;
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let sig = if force { Signal::SIGKILL } else { Signal::SIGTERM };
        match kill(Pid::from_raw(pid), sig) {
            Ok(()) => Ok(()),
            Err(Errno::EPERM) => {
                Err(format!("Cannot kill process {pid}: permission denied (it is another user's)"))
            }
            Err(Errno::ESRCH) => Err(format!("Process {pid} no longer exists")),
            Err(e) => Err(format!("Cannot kill process {pid}: {e}")),
        }
    }
    #[cfg(not(unix))]
    {
        // Elsewhere (Windows) sysinfo's kill() maps to TerminateProcess, which
        // has no graceful/force distinction, so `force` is ignored.
        let _ = force;
        let mut s = sysinfo::System::new();
        s.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        match s.process(sysinfo::Pid::from_u32(pid as u32)) {
            Some(p) if p.kill() => Ok(()),
            Some(_) => Err(format!("Cannot kill process {pid}")),
            None => Err(format!("Process {pid} no longer exists")),
        }
    }
}
