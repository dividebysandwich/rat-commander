//! Confirmation dialog (yes/no, multi-button menus, danger prompts).

use super::widgets::*;
use super::{DialogResult, Submit};
use crate::ops::progress::TaskId;

// ---------------------------------------------------------------------------
// Confirm dialog
// ---------------------------------------------------------------------------

/// One button in a [`ConfirmDialog`]. A `None` action simply cancels.
pub(crate) struct ConfirmButton {
    pub(crate) label: String,
    action: Option<Submit>,
}

/// Name a set of files for a prompt: the single name in quotes, else a count.
fn describe(names: &[String]) -> String {
    match names {
        [one] => format!("\"{one}\""),
        _ => format!("{} selected items", names.len()),
    }
}

pub struct ConfirmDialog {
    pub title: String,
    pub message: String,
    pub(crate) buttons: Vec<ConfirmButton>,
    /// Index of the currently focused button.
    pub(crate) focus: usize,
    /// When true, the dialog is drawn in red to flag a dangerous operation.
    pub(crate) danger: bool,
    /// Optional box-width override (for menus with many/long buttons).
    width: Option<u16>,
    /// Optional box-height override (for a message of several lines).
    height: Option<u16>,
}

impl ConfirmDialog {
    fn yes_no(
        title: &str,
        message: String,
        submit: Submit,
        yes_label: &str,
        no_label: &str,
        no_submit: Option<Submit>,
    ) -> Self {
        ConfirmDialog {
            title: title.to_string(),
            message,
            buttons: vec![
                ConfirmButton { label: yes_label.to_string(), action: Some(submit) },
                ConfirmButton { label: no_label.to_string(), action: no_submit },
            ],
            focus: 0,
            danger: false,
            width: None,
            height: None,
        }
    }

    /// A three-button save / discard / cancel modal. Cancel resumes editing.
    fn save_discard_cancel(title: &str, message: String, save: Submit, discard: Submit) -> Self {
        ConfirmDialog {
            title: title.to_string(),
            message,
            buttons: vec![
                ConfirmButton { label: "Save".to_string(), action: Some(save) },
                ConfirmButton { label: "Discard".to_string(), action: Some(discard) },
                ConfirmButton { label: "Cancel".to_string(), action: None },
            ],
            focus: 0,
            danger: false,
            width: None,
            height: None,
        }
    }

    pub fn delete(targets: Vec<VfsPath>) -> Self {
        let message = if targets.len() == 1 {
            format!("Delete \"{}\"?", targets[0].file_name())
        } else {
            format!("Delete {} selected items?", targets.len())
        };
        Self::yes_no("Delete", message, Submit::Delete(targets), "Yes", "No", None)
    }

    /// The *permanent* delete prompt, used when the trash is enabled and the
    /// user asked for Shift-F8. Marked `danger` so it is visibly not the
    /// ordinary, recoverable F8 — this one cannot be undone.
    pub fn delete_permanently(targets: Vec<VfsPath>) -> Self {
        let message = if targets.len() == 1 {
            format!("Permanently delete \"{}\"?", targets[0].file_name())
        } else {
            format!("Permanently delete {} selected items?", targets.len())
        };
        let mut d =
            Self::yes_no("Delete", message, Submit::Delete(targets), "Delete", "Cancel", None);
        d.danger = true;
        d.focus = 1; // default to Cancel: this is the irreversible one
        d
    }

    /// The everyday F8 prompt when the trash is on: recoverable, so it is not
    /// marked `danger` and defaults to going ahead.
    pub fn trash(targets: Vec<VfsPath>) -> Self {
        let message = if targets.len() == 1 {
            format!("Move \"{}\" to the Trash?", targets[0].file_name())
        } else {
            format!("Move {} selected items to the Trash?", targets.len())
        };
        Self::yes_no("Delete", message, Submit::Trash(targets), "Move", "Cancel", None)
    }

    /// Copying into an archive rebuilds the whole container in one pass, so the
    /// overwrite question is asked once, up front, naming every member the copy
    /// would replace — rather than file by file the way a filesystem copy does.
    pub fn archive_overwrite(names: &[String], request: Box<crate::ops::ArchiveAdd>) -> Self {
        // The box is a fixed height, so this counts rather than lists — the same
        // way the delete prompt does for a multi-file selection.
        let what = match names {
            [one] => format!("\"{}\" already exists", one.trim_start_matches('/')),
            _ => format!("{} files already exist", names.len()),
        };
        let message = format!("{what} in the archive.\n\nReplace?");
        let mut d = Self::yes_no(
            "File exists",
            message,
            Submit::ArchiveAdd(request),
            "Replace",
            "Cancel",
            None,
        );
        d.danger = true;
        d
    }

    /// `git rm` — the files leave the index *and* the working tree, so this is a
    /// real deletion and is flagged as dangerous.
    pub fn git_remove(names: &[String], args: Vec<String>) -> Self {
        let message = format!(
            "Remove {} from the repository and delete {} on disk?",
            describe(names),
            if names.len() == 1 { "it" } else { "them" }
        );
        let mut d = Self::yes_no(
            "git rm",
            message,
            Submit::GitRun { title: "rm".into(), args },
            "Remove",
            "Cancel",
            None,
        );
        d.danger = true;
        d
    }

    /// `git restore` — throws away uncommitted edits, which git cannot undo.
    /// Discarding a hunk throws away a change that was never committed, so
    /// there is nowhere to get it back from.
    pub fn discard_hunk() -> Self {
        let mut d = Self::yes_no(
            "Discard hunk",
            "Discard this hunk from the working file?\nThis cannot be undone.".to_string(),
            Submit::DiscardHunk,
            "Discard",
            "Cancel",
            None,
        );
        d.danger = true;
        d
    }

    /// Dropping a stash discards it for good — `git stash drop` leaves only a
    /// dangling commit no listing will show you again.
    pub fn git_drop_stash(label: &str, args: Vec<String>) -> Self {
        let mut d = Self::yes_no(
            "git stash drop",
            format!("Drop {label}?\nThis cannot be undone."),
            Submit::GitRun { title: "stash drop".into(), args },
            "Drop",
            "Cancel",
            None,
        );
        d.danger = true;
        d
    }

    pub fn git_restore(names: &[String], args: Vec<String>) -> Self {
        let message = format!(
            "Discard all uncommitted changes to {}?\nThis cannot be undone.",
            describe(names)
        );
        let mut d = Self::yes_no(
            "git restore",
            message,
            Submit::GitRun { title: "restore".into(), args },
            "Discard",
            "Cancel",
            None,
        );
        d.danger = true;
        d
    }

    /// `git init` in a directory that isn't a repository yet.
    pub fn git_init(dir: &str) -> Self {
        Self::yes_no(
            "git init",
            format!("Create a new Git repository in\n{dir}?"),
            Submit::GitRun { title: "init".into(), args: crate::git::ops::init_args() },
            "Create",
            "Cancel",
            None,
        )
    }

    pub fn quit() -> Self {
        Self::yes_no(
            "Quit",
            "Do you really want to quit Rat Commander?".to_string(),
            Submit::Quit,
            "Yes",
            "No",
            None,
        )
    }

    /// Quitting while file operations (or a flash) still run: they are
    /// aborted on the way out, so say so first.
    pub fn quit_running(count: usize) -> Self {
        let what = if count == 1 {
            "A file operation is still running".to_string()
        } else {
            format!("{count} file operations are still running")
        };
        let mut d = Self::yes_no(
            "Quit",
            format!("{what}. Quitting aborts it, leaving it unfinished. Quit anyway?"),
            Submit::Quit,
            "Quit",
            "Cancel",
            None,
        );
        d.danger = true;
        d.focus = 1;
        d
    }

    /// Shown when Rat Commander is started inside its own Ctrl-O subshell: this
    /// nested instance can't run its own subshell. Offer to continue without it
    /// (the safe default) or quit back to the first instance's subshell.
    pub fn subshell_nested() -> Self {
        // Translated at construction (the caller raises this only after the UI
        // language is loaded). "Rat Commander"/"Ctrl-O" stay verbatim.
        let title = crate::l10n::trd("Subshell disabled");
        let message = crate::l10n::trd(
            "Rat Commander is already running in a subshell on this terminal. \
             Subshell (Ctrl-O) support will be disabled for this instance.",
        );
        let cont = crate::l10n::trd("Continue");
        let quit = crate::l10n::trd("Quit");
        let mut d =
            Self::from_buttons(&title, message, vec![(&cont, None), (&quit, Some(Submit::Quit))]);
        d.focus = 0; // Continue: keep this instance running (subshell off)
        d
    }

    /// A choice dialog with arbitrary buttons (a `None` action cancels).
    fn from_buttons(title: &str, message: String, buttons: Vec<(&str, Option<Submit>)>) -> Self {
        ConfirmDialog {
            title: title.to_string(),
            message,
            buttons: buttons
                .into_iter()
                .map(|(label, action)| ConfirmButton { label: label.to_string(), action })
                .collect(),
            focus: 0,
            danger: false,
            width: None,
            height: None,
        }
    }

    /// A step was refused by the filesystem. Offers to retry it with elevated
    /// privileges, to leave that one file alone, or to give up — and, because a
    /// denied tree usually denies every file in it, "…all" forms of the first
    /// two so the user answers once rather than hundreds of times.
    ///
    /// When `sudo` cannot help (a remote server, or inside an archive) the
    /// escalate buttons are simply absent rather than present and useless.
    pub fn permission_denied(info: &crate::ops::progress::DeniedInfo) -> Self {
        use crate::ops::progress::PrivDecision;
        let id = info.id;
        let answer = |d: PrivDecision| Some(Submit::PrivilegeAnswer(id, d));
        let message = format!("{} \"{}\" was refused: permission denied.", info.verb, info.path);

        let mut buttons: Vec<(&str, Option<Submit>)> = Vec::new();
        if info.escalatable {
            buttons.push(("As root", answer(PrivDecision::Escalate)));
            buttons.push(("Root all", answer(PrivDecision::EscalateAll)));
        }
        buttons.push(("Skip", answer(PrivDecision::Skip)));
        buttons.push(("Skip all", answer(PrivDecision::SkipAll)));
        buttons.push(("Abort", answer(PrivDecision::Abort)));

        let mut d = Self::from_buttons("Permission denied", message, buttons);
        d.width = Some(70);
        // Default to the safe answer, not the privileged one.
        d.focus = if info.escalatable { 2 } else { 0 };
        d
    }

    /// Action menu for a block device: Mount/Format/Flash/Create image when free,
    /// Unmount/Flash/Create image when mounted.
    pub fn device_menu(d: &crate::mount::BlockDevice) -> Self {
        let target = crate::flash::FlashTarget::from_device(d);
        let flash = ("Flash image", Some(Submit::FlashBrowse(target.clone())));
        let create = ("Create image", Some(Submit::ImageBrowse(target)));
        // Something in use (mounted, swap, RAID/LVM/LUKS) is never offered for
        // formatting or flashing: writing under a live filesystem corrupts it.
        let mut m = match (d.mountpoint.as_deref(), &d.in_use) {
            (Some(mp), _) => Self::from_buttons(
                "Device",
                format!("{}  ({})  mounted at {mp}", d.name, d.dev),
                vec![
                    ("Unmount", Some(Submit::AskUnmount(mp.to_string()))),
                    create,
                    ("Cancel", None),
                ],
            ),
            (None, Some(why)) => Self::from_buttons(
                "Device",
                format!("{}  ({})  in use: {why}", d.name, d.dev),
                vec![("Mount", Some(Submit::MountDevice(d.dev.clone()))), create, ("Cancel", None)],
            ),
            (None, None) => Self::from_buttons(
                "Device",
                format!("{}  ({})", d.name, d.dev),
                vec![
                    ("Mount", Some(Submit::MountDevice(d.dev.clone()))),
                    ("Format", Some(Submit::FormatDevice(d.dev.clone()))),
                    flash,
                    create,
                    ("Cancel", None),
                ],
            ),
        };
        m.width = Some(78); // room for the longer action buttons on one row
        m
    }

    /// Final (destructive) confirmation before flashing an image to a device.
    pub fn flash_confirm(spec: crate::flash::FlashSpec) -> Self {
        let msg = format!(
            "ERASE ALL DATA on {} and write \"{}\" ({})?",
            spec.target.describe(),
            spec.image_name,
            human_size(spec.image_size),
        );
        let mut d = Self::from_buttons(
            "Flash image",
            msg,
            vec![("Flash", Some(Submit::DoFlash(spec))), ("Cancel", None)],
        );
        // Erasing a device takes a deliberate choice: Cancel has the focus.
        d.danger = true;
        d.focus = 1;
        d
    }

    /// Loud red warning before flashing a *non-removable* device (likely a fixed
    /// or system disk). Defaults focus to Cancel.
    pub fn flash_danger(spec: crate::flash::FlashSpec) -> Self {
        let dev = spec.target.dev.clone();
        let mut d = Self::from_buttons(
            "DANGER",
            format!(
                "{dev} is NOT a removable device — it may be a system or data disk. \
                 Flashing will destroy everything on it and can make your system \
                 unbootable. Continue anyway?"
            ),
            vec![("Continue", Some(Submit::FlashConfirm(spec))), ("Cancel", None)],
        );
        d.danger = true;
        d.focus = 1; // Cancel
        d
    }

    /// Final confirmation before overwriting an existing image file.
    pub fn image_overwrite(spec: crate::flash::ImageSpec) -> Self {
        Self::yes_no(
            "Overwrite",
            format!("\"{}\" already exists. Overwrite it?", spec.dest_name),
            Submit::DoImage(spec),
            "Overwrite",
            "Cancel",
            None,
        )
    }

    /// Asked when the user hits Abort during a flash/imaging task: resume, or
    /// really abort (discarding whatever has been written so far).
    pub fn abort_flash(id: TaskId) -> Self {
        let mut d = Self::from_buttons(
            "Abort?",
            "The operation is still in progress. Resume, or abort and discard \
             what has been written so far?"
                .to_string(),
            vec![("Resume", Some(Submit::FlashResume)), ("Abort", Some(Submit::FlashAbort(id)))],
        );
        d.danger = true;
        d.focus = 0; // Resume (the safe choice)
        d
    }

    /// Action menu for a mount point: Unmount / Sync.
    pub fn mount_menu(mountpoint: &str) -> Self {
        Self::from_buttons(
            "Mount",
            mountpoint.to_string(),
            vec![
                ("Unmount", Some(Submit::AskUnmount(mountpoint.to_string()))),
                ("Sync", Some(Submit::SyncPath(mountpoint.to_string()))),
                ("Cancel", None),
            ],
        )
    }

    /// Confirm unmounting a mount point.
    pub fn unmount(mountpoint: &str) -> Self {
        Self::yes_no(
            "Unmount",
            format!("Unmount \"{mountpoint}\"?"),
            Submit::DoUnmount(mountpoint.to_string()),
            "Unmount",
            "Cancel",
            None,
        )
    }

    /// A loud, red warning before unmounting an essential system mount point
    /// (`/`, `/boot`, …). Defaults the focus to Cancel so a stray Enter is safe.
    pub fn unmount_danger(mountpoint: &str) -> Self {
        let mut d = Self::from_buttons(
            "DANGER",
            format!(
                "\"{mountpoint}\" is an essential system mount point. \
                 Unmounting it may make your system unusable or unbootable. \
                 Continue anyway?"
            ),
            vec![
                ("Unmount anyway", Some(Submit::DoUnmount(mountpoint.to_string()))),
                ("Cancel", None),
            ],
        );
        d.danger = true;
        d.focus = 1; // Cancel
        d
    }

    /// Final (destructive) confirmation before formatting a device.
    /// `about` describes the device (model, size, what is on it now), so the
    /// one about to be erased can be recognised.
    pub fn format(spec: crate::mount::FormatSpec, about: &str) -> Self {
        let msg = format!("ERASE ALL DATA on {about} and create a {} filesystem?", spec.fs.label());
        let mut d = Self::from_buttons(
            "Format",
            msg,
            vec![("Format", Some(Submit::DoFormat(spec))), ("Cancel", None)],
        );
        d.danger = true;
        d.focus = 1;
        d
    }

    /// Confirm permanently disconnecting a remote session.
    pub fn disconnect_session(id: usize, label: &str) -> Self {
        Self::yes_no(
            "Disconnect",
            format!("Disconnect from \"{label}\"?"),
            Submit::DisconnectSession(id),
            "Yes",
            "No",
            None,
        )
    }

    /// Confirm creating a missing mount point before mounting.
    pub fn create_mountpoint(device: &str, path: &str) -> Self {
        Self::yes_no(
            "Create mount point",
            format!("\"{path}\" does not exist. Create it and mount {device} there?"),
            Submit::MountCreate { device: device.to_string(), path: path.to_string() },
            "Create",
            "Cancel",
            None,
        )
    }

    /// Confirm opening/executing a file with its default application.
    pub fn execute(name: &str, path: std::path::PathBuf) -> Self {
        Self::yes_no(
            "Open file",
            format!("Open \"{name}\" with its default application?"),
            Submit::OpenWith(path),
            "Open",
            "Cancel",
            None,
        )
    }

    /// Confirm running a local executable file directly (ELF binary, script, …).
    pub fn run_program(name: &str, path: std::path::PathBuf) -> Self {
        Self::yes_no(
            "Execute file",
            format!("Execute \"{name}\"?"),
            Submit::RunProgram(path),
            "Execute",
            "Cancel",
            None,
        )
    }

    /// Confirm deleting one file picked out inside a disk-explorer box. The
    /// label is the `dir/relative/path` shown in the treemap, so it is obvious
    /// which of the listed big files is about to go.
    /// `trash`: the file goes to the trash rather than being deleted for good.
    pub fn delete_disk_file(label: &str, path: std::path::PathBuf, trash: bool) -> Self {
        if trash {
            return Self::yes_no(
                "Move to Trash",
                format!("Move \"{label}\" to the Trash?"),
                Submit::DeleteDiskFile(path),
                "Move",
                "Cancel",
                None,
            );
        }
        let mut d = Self::yes_no(
            "Delete permanently",
            format!("Permanently delete \"{label}\"? It cannot be restored."),
            Submit::DeleteDiskFile(path),
            "Delete",
            "Cancel",
            None,
        );
        d.danger = true;
        d.focus = 1;
        d
    }

    /// Confirm killing a process (from the process explorer).
    pub fn kill(pid: i32, name: &str, force: bool) -> Self {
        let how = if force { "Force-kill (SIGKILL)" } else { "Kill (SIGTERM)" };
        Self::yes_no(
            "Kill process",
            format!("{how} process {pid} \"{name}\"?"),
            Submit::KillProcess { pid, force },
            "Kill",
            "Cancel",
            None,
        )
    }

    /// The editor's save/discard/cancel modal. Save & quit, Discard & quit, or
    /// Cancel/Esc to resume editing.
    pub fn editor_quit(name: &str) -> Self {
        Self::save_discard_cancel(
            "File modified",
            format!("\"{name}\" has unsaved changes. Save before closing?"),
            Submit::EditorSaveQuit,
            Submit::EditorDiscardQuit,
        )
    }

    /// Confirm an explicit F2 save in the editor. Save (default) / Cancel.
    pub fn save_editor(name: &str) -> Self {
        Self::yes_no(
            "Save file",
            format!("Save changes to \"{name}\"?"),
            Submit::EditorSave,
            "Save",
            "Cancel",
            None,
        )
    }

    /// The file about to be saved was changed on disk by something else since
    /// it was read: saving would throw that change away.
    pub fn changed_on_disk(what: &str, overwrite: Submit) -> Self {
        let mut d = Self::yes_no(
            "File changed on disk",
            format!(
                "{what} has been changed on disk since it was opened. Saving now replaces \
                 those changes with yours. Save anyway?"
            ),
            overwrite,
            "Overwrite",
            "Cancel",
            None,
        );
        d.danger = true;
        d.focus = 1;
        d
    }

    /// Confirm an explicit F2 save in the file-comparison view.
    pub fn save_diff() -> Self {
        Self::yes_no(
            "Save files",
            "Save the changed file(s)?".to_string(),
            Submit::DiffSave,
            "Save",
            "Cancel",
            None,
        )
    }

    /// The diff view's save/discard/cancel modal. Save & close, Discard & close,
    /// or Cancel/Esc to resume editing.
    pub fn diff_quit() -> Self {
        Self::save_discard_cancel(
            "Files modified",
            "Save changes before closing the comparison?".to_string(),
            Submit::DiffSaveQuit,
            Submit::DiffDiscardQuit,
        )
    }

    /// An FTPS server's certificate isn't trusted: trust it for that server
    /// from now on, or not. When another certificate was trusted for it
    /// before, the prompt is a warning and Cancel has the focus.
    pub fn untrusted_certificate(f: &crate::vfs::remote::tls::CertFailure) -> Self {
        let sha =
            f.sha256.as_bytes().chunks(32).map(|c| String::from_utf8_lossy(c)).collect::<Vec<_>>();
        let lead = if f.pinned_other {
            "This is NOT the certificate trusted before for this server. It may have been replaced — or someone may be intercepting the connection."
        } else {
            "Trust this certificate for this server from now on?"
        };
        let message = format!(
            "{} presented a certificate that isn't trusted: {}.\n\n{}\nIssued by {}\nValid until {}\nSHA-256 {}\n        {}\n\n{lead}",
            f.host_port,
            f.reason,
            f.subject,
            f.issuer,
            f.not_after,
            sha.first().map(|s| s.as_ref()).unwrap_or(""),
            sha.get(1).map(|s| s.as_ref()).unwrap_or(""),
        );
        let title = if f.pinned_other { "Certificate changed" } else { "Untrusted certificate" };
        let mut d = Self::yes_no(
            title,
            message,
            Submit::TrustCertificate { host_port: f.host_port.clone(), sha256: f.sha256.clone() },
            "Trust",
            "Cancel",
            None,
        );
        d.width = Some(76);
        d.height = Some(16);
        if f.pinned_other {
            d.danger = true;
            d.focus = 1;
        }
        d
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> DialogResult {
        match key.code {
            KeyCode::Esc => DialogResult::Cancel,
            KeyCode::Left => {
                let n = self.buttons.len();
                self.focus = (self.focus + n - 1) % n;
                DialogResult::None
            }
            KeyCode::Right | KeyCode::Tab => {
                self.focus = (self.focus + 1) % self.buttons.len();
                DialogResult::None
            }
            KeyCode::Enter => self.activate(self.focus),
            KeyCode::Char(c) => {
                let c = c.to_ascii_lowercase();
                let n_alias = c == 'n' && self.buttons.len() >= 2;
                // y/n alias the first two buttons; otherwise match a button's
                // leading letter (S)ave / (D)iscard / (C)ancel / (K)ill / (N)o.
                let idx = if c == 'y' {
                    Some(0)
                } else if c == 'n' && self.buttons.len() >= 2 {
                    Some(1)
                } else {
                    self.buttons.iter().position(|b| {
                        b.label.chars().next().map(|x| x.to_ascii_lowercase()) == Some(c)
                    })
                };
                match idx {
                    // On a dangerous question a letter only moves to its button
                    // (Enter then confirms), so a stray key cannot erase a disk;
                    // backing out still works at once.
                    Some(i) if self.danger && self.buttons[i].action.is_some() && !n_alias => {
                        self.focus = i;
                        DialogResult::None
                    }
                    Some(i) => self.activate(i),
                    None => DialogResult::None,
                }
            }
            _ => DialogResult::None,
        }
    }

    fn activate(&mut self, idx: usize) -> DialogResult {
        self.focus = idx;
        match self.buttons.get_mut(idx).and_then(|b| b.action.take()) {
            Some(s) => DialogResult::Submit(s),
            None => DialogResult::Cancel,
        }
    }

    /// Hit-test a click against the centered button row. Returns `None` for
    /// clicks that miss every button.
    pub(crate) fn handle_click(&mut self, rect: Rect, col: u16, row: u16) -> DialogResult {
        if row != rect.y + rect.height.saturating_sub(2) {
            return DialogResult::None;
        }
        let labels = self.button_labels();
        let total: usize = labels.iter().map(|l| l.chars().count()).sum::<usize>()
            + 3 * labels.len().saturating_sub(1);
        let inner_x = rect.x + 1;
        let inner_w = rect.width.saturating_sub(2) as usize;
        let mut x = inner_x + (inner_w.saturating_sub(total) / 2) as u16;
        for (i, l) in labels.iter().enumerate() {
            let w = l.chars().count() as u16;
            if col >= x && col < x + w {
                return self.activate(i);
            }
            x += w + 3;
        }
        DialogResult::None
    }

    fn button_labels(&self) -> Vec<String> {
        self.buttons.iter().map(|b| format!("[ {} ]", b.label)).collect()
    }

    /// The centered box geometry, matching [`Self::render`], so mouse hit-testing
    /// and drawing agree (the danger variant is a touch larger).
    pub(crate) fn box_rect(&self, area: Rect) -> Rect {
        let (w, h) = if self.danger { (58u16, 9u16) } else { (54u16, 7u16) };
        let (w, h) = (self.width.unwrap_or(w), self.height.unwrap_or(h));
        centered(area, w.min(area.width.saturating_sub(4)), h)
    }

    pub(crate) fn render(&self, f: &mut Frame, area: Rect, theme: &Theme, gfx: Option<&mut Gfx>) {
        let rect = self.box_rect(area);
        draw_shadow(f, rect, theme);
        f.render_widget(Clear, rect);
        let block = if self.danger {
            danger_block(&self.title, theme)
        } else {
            dialog_block(&self.title, theme)
        };
        let inner = block.inner(rect);
        f.render_widget(block, rect);

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(inner);

        let msg_fg = if self.danger { theme.error_fg } else { theme.dialog_fg };
        f.render_widget(
            Paragraph::new(self.message.clone())
                .wrap(Wrap { trim: true })
                .style(
                    Style::default().fg(msg_fg).bg(theme.dialog_bg).add_modifier(if self.danger {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
                )
                .alignment(ratatui::layout::Alignment::Center),
            rows[0],
        );

        let labels = self.button_labels();
        let mut gfx = gfx;
        if gfx.as_deref().is_some_and(|g| g.buttons_ok()) {
            // Graphical buttons: lay them out exactly as `handle_click` computes
            // the hit zones so clicks still land.
            let total: usize = labels.iter().map(|l| l.chars().count()).sum::<usize>()
                + 3 * labels.len().saturating_sub(1);
            let mut x = inner.x + (inner.width.saturating_sub(total as u16)) / 2;
            let y = rows[1].y;
            for (i, (label, btn)) in labels.iter().zip(self.buttons.iter()).enumerate() {
                let w = label.chars().count() as u16;
                gfx_button(
                    f,
                    gfx.as_deref_mut(),
                    Slot::Button(i as u16),
                    Rect { x, y, width: w, height: 1 },
                    &btn.label,
                    i == self.focus,
                    theme,
                );
                x += w + 3;
            }
        } else {
            let mut spans = Vec::new();
            for (i, label) in labels.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::raw("   "));
                }
                spans.push(button(label, i == self.focus, theme));
            }
            f.render_widget(
                Paragraph::new(Line::from(spans))
                    .alignment(ratatui::layout::Alignment::Center)
                    .style(Style::default().bg(theme.dialog_bg)),
                rows[1],
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn subshell_nested_defaults_to_continue_and_can_quit() {
        // Two buttons; "Continue" is focused so a stray Enter keeps running.
        let mut d = ConfirmDialog::subshell_nested();
        assert_eq!(d.buttons.len(), 2);
        assert_eq!(d.focus, 0, "Continue is the default focus");
        // Enter on Continue cancels the dialog (keeps this instance running).
        assert!(matches!(d.handle_key(press(KeyCode::Enter)), DialogResult::Cancel));

        // Moving to the second button and confirming quits this instance.
        let mut d = ConfirmDialog::subshell_nested();
        d.handle_key(press(KeyCode::Right)); // focus → Quit
        assert!(matches!(d.handle_key(press(KeyCode::Enter)), DialogResult::Submit(Submit::Quit)));
    }
}
