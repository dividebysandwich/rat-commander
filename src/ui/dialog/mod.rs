//! Modal dialogs: text input, confirmation, progress, and messages.
//!
//! Phase 1 keeps these in one module as small state machines. Each dialog
//! consumes key events and reports a [`DialogResult`]; the app acts on
//! `Submit`/`Abort` outcomes.

pub(crate) mod widgets;

mod backgroundops;
mod checksum;
mod compare;
mod confirm;
mod dirhistory;
mod drive;
mod find;
mod flash;
mod form;
mod geomap;
mod gitout;
mod goto;
mod history;
mod hotlist;
mod input;
mod message;
mod multirename;
mod overwrite;
mod palette;
mod progress;
mod receive;
mod saveas;
mod search;
mod select;
mod send;
mod stash;
mod syncpreview;
mod tabpicker;
mod tagkey;
mod templatepicker;
mod usermenu;

// Shared widget helpers used by `src/disk/render.rs` and kept accessible at the
// dialog module root.
pub use widgets::centered;

// Re-exported so the in-module test suite (`mod tests`) can reach these via
// `use super::*`.
#[cfg(test)]
pub(crate) use flash::SaveFocus;
#[cfg(test)]
pub(crate) use widgets::mix_rgb;

pub use backgroundops::{BackgroundOpsDialog, BgRow};
pub use checksum::ChecksumResultDialog;
pub use compare::CompareDialog;
pub use confirm::ConfirmDialog;
pub use dirhistory::DirHistoryDialog;
pub use drive::DriveDialog;
pub use find::{FindDialog, FindParams};
pub use flash::{FileBrowserDialog, FlashTargetDialog, ImageSaveDialog};
pub use form::{FormDialog, SettingsTab, ssh_config_entries};
#[cfg(test)]
pub(crate) use form::{HELP_ROWS, HELP_WIDTH, settings_help_texts};
pub use geomap::GeoMapDialog;
pub use gitout::GitOutputDialog;
pub use goto::GotoDialog;
pub use history::ShellHistoryDialog;
pub use hotlist::{HotlistDialog, HotlistOutcome};
pub use input::{InputDialog, InputPurpose};
pub use message::MessageDialog;
pub use multirename::MultiRenameDialog;
pub use overwrite::OverwriteDialog;
pub use palette::{
    BoolSetting, CommandPaletteDialog, PaletteAction, PaletteCategory, PaletteEntry,
};
pub use progress::{BusyDialog, ProgressDialog, SpeedChart};
pub use receive::ReceiveDialog;
pub use saveas::SaveAsDialog;
pub use search::{SearchReplaceDialog, SearchReplaceParams};
pub use select::SelectDialog;
pub use send::SendFileDialog;
pub use stash::StashDialog;
pub use syncpreview::SyncPreviewDialog;
pub use tabpicker::TabPickerDialog;
pub use tagkey::TagKeyDialog;
pub use templatepicker::TemplatePickerDialog;
pub use usermenu::UserMenuDialog;

use crate::ops::progress::{OverwriteDecision, TaskId};
use crate::ui::theme::Theme;
use crate::vfs::VfsPath;
use crate::vfs::remote::{Protocol, RemoteCreds};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

/// The active modal dialog (only one at a time).
#[allow(clippy::large_enum_variant)]
pub enum Dialog {
    Input(InputDialog),
    Confirm(ConfirmDialog),
    Progress(ProgressDialog),
    /// A non-dismissible "working…" spinner shown while a blocking background
    /// operation (e.g. formatting a disk) runs.
    Busy(BusyDialog),
    /// The viewer's "Goto" dialog (line / percent / byte offset).
    Goto(GotoDialog),
    /// Pick which block device to flash an image onto.
    FlashTarget(FlashTargetDialog),
    /// A small file browser for choosing an image to flash.
    FileBrowser(FileBrowserDialog),
    /// A "save as" browser for choosing where to write a device image.
    ImageSave(ImageSaveDialog),
    /// The editor's "Save as" browser (choose a path to write the buffer to).
    SaveAs(SaveAsDialog),
    /// The Windows drive-letter picker.
    Drive(DriveDialog),
    /// The multi-file rename dialog.
    MultiRename(MultiRenameDialog),
    Message(MessageDialog),
    Form(FormDialog),
    Select(SelectDialog),
    SearchReplace(SearchReplaceDialog),
    Find(FindDialog),
    UserMenu(UserMenuDialog),
    Overwrite(OverwriteDialog),
    Compare(CompareDialog),
    /// The result of a File → Checksum computation (digest + pass/fail verdict).
    ChecksumResult(ChecksumResultDialog),
    /// The list of running background transfers.
    BackgroundOps(BackgroundOpsDialog),
    /// The Ctrl-H command history window, shown above the command line.
    ShellHistory(ShellHistoryDialog),
    /// The Ctrl-P command palette (fuzzy search over actions/settings/etc.).
    CommandPalette(CommandPaletteDialog),
    /// The Ctrl-\ directory hotlist (bookmarked directories).
    Hotlist(HotlistDialog),
    /// The "Send file over LAN" QR-code sharing dialog.
    SendFile(SendFileDialog),
    /// The "Receive files over LAN" QR-code upload dialog.
    Receive(ReceiveDialog),
    /// Raw `git` command output (scrollable, with a Close button).
    GitOutput(GitOutputDialog),
    /// The directory-sync plan, shown before any of it runs.
    SyncPreview(SyncPreviewDialog),
    /// The Alt-H directory history (the active panel's visited directories).
    DirHistory(DirHistoryDialog),
    /// The active panel's open tabs, for picking one (Alt-J).
    TabPicker(TabPickerDialog),
    /// The repository's stashes, with show/apply/pop/drop on them.
    Stash(StashDialog),
    /// The editor's GeoJSON drawn over a world map.
    GeoMap(Box<GeoMapDialog>),
    /// The hex editor's binary template picker.
    TemplatePicker(Box<TemplatePickerDialog>),
    /// The tag page's "add a tag" key picker.
    TagKey(Box<TagKeyDialog>),
}

/// What the app should do after a dialog handles a key.
#[allow(clippy::large_enum_variant)]
pub enum DialogResult {
    /// Key consumed; keep the dialog open.
    None,
    /// Close the dialog with no further action.
    Cancel,
    /// Close and perform this action.
    Submit(Submit),
    /// Abort the running task with this id (from the progress dialog).
    Abort(TaskId),
    /// Send the running transfer with this id to the background (close its
    /// progress dialog but keep the task running).
    Background(TaskId),
    /// The user answered an overwrite prompt for the given task.
    Overwrite(TaskId, OverwriteDecision),
}

/// A confirmed user intent produced by a dialog.
#[allow(clippy::large_enum_variant)]
pub enum Submit {
    MkDir(String),
    /// Shift-F4: open the editor on this file name, taken relative to the active
    /// panel's directory (the file need not exist yet).
    EditNewFile(String),
    Copy(Vec<VfsPath>, String),
    Move(Vec<VfsPath>, String),
    /// Rename a file in place: the new name (or path) is relative to its own
    /// directory.
    Rename(VfsPath, String),
    Delete(Vec<VfsPath>),
    Quit,
    EditorSaveQuit,
    EditorDiscardQuit,
    /// Confirmed F2 save in the editor (no quit).
    EditorSave,
    /// Save the editor's file although it changed on disk since it was read
    /// (and close the editor afterwards when `true`).
    EditorSaveForce(bool),
    /// "Save as" target chosen for the editor: write the buffer to this path.
    EditorSaveAs(std::path::PathBuf),
    /// A path chosen in the editor's file browser for one of the File menu's
    /// open / insert / copy-to actions.
    EditorBrowsed(crate::editor::BrowseKind, std::path::PathBuf),
    /// Move the editor's cursor to this byte offset of its text (the GeoJSON
    /// map's Go to).
    EditorGotoOffset(usize),
    /// Jump the editor to a line (the text typed into its "go to line" prompt).
    EditorGotoLine(String),
    /// Move the binary compare's cursor to the offset typed.
    HexDiffGoto(String),
    /// Pin an FTPS server's certificate and connect again.
    TrustCertificate {
        host_port: String,
        sha256: String,
    },
    /// Use this binary template in the hex editor, or none.
    EditorTemplate(Option<Box<crate::bt::header::TemplateInfo>>),
    /// Open this binary template for editing.
    EditorEditTemplate(Box<crate::bt::header::TemplateInfo>),
    /// Start a new binary template with this name.
    EditorNewTemplate(String),
    /// Run this command and insert its output at the editor's cursor.
    EditorPasteOutput(String),
    /// Sort the editor's marked block with these options.
    EditorSort {
        reverse: bool,
        ignore_case: bool,
        unique: bool,
    },
    /// New editor options accepted in the editor's Options → General dialog.
    EditorOptions(Box<crate::config::EditorOptions>),
    /// Confirmed F2 save in the file-comparison view.
    DiffSave,
    /// Close the file-comparison view, saving changes first.
    DiffSaveQuit,
    /// Save the comparison's changed files although one changed on disk since
    /// it was read (and close the view afterwards when `true`).
    DiffSaveForce(bool),
    /// Close the file-comparison view, discarding changes.
    DiffDiscardQuit,
    /// Select/unselect files by pattern with options.
    Select {
        select: bool,
        pattern: String,
        files_only: bool,
        case_sensitive: bool,
        shell: bool,
    },
    /// Editor search or search-and-replace.
    SearchReplace(SearchReplaceParams),
    /// Find-file request.
    Find(FindParams),
    /// A shell command whose output names the files to panelize.
    Panelize(String),
    /// Set permissions on these targets to `mode`; recurse into directories when
    /// the flag is set.
    Chmod(Vec<VfsPath>, u32, bool),
    /// Set ownership of these targets; recurse into directories when the flag is
    /// set.
    Chown(Vec<VfsPath>, String, String, bool),
    Symlink {
        dir: VfsPath,
        target: String,
        name: String,
    },
    Settings(SettingsValues),
    /// Compress these (local) sources into an archive of the given name.
    Compress(Vec<VfsPath>, String),
    /// Go ahead with a bulk archive add whose overwrite prompt was confirmed.
    ArchiveAdd(Box<crate::ops::ArchiveAdd>),
    /// Jump the active panel to this directory (picked from the Alt-H history).
    GotoDir(Box<VfsPath>),
    /// Open the sync options dialog (from the Compare-directories dialog).
    OpenSync,
    /// Plan a directory sync in this mode (active panel → other panel); the
    /// resulting plan is shown for confirmation before anything runs.
    SyncPlan(crate::ops::sync::SyncMode),
    /// Execute a previewed sync plan through the ops engine.
    SyncRun(Box<crate::ops::sync::SyncPlan>),
    /// Run `git <args>` in the active panel's directory and show its output.
    /// Every guided Git dialog funnels into this one variant, having already
    /// built its argument list (see [`form::GitForm`]). `title` names the command
    /// in the output box (e.g. `"push"`).
    /// The discard-hunk confirmation came back yes.
    DiscardHunk,
    /// Ask before dropping a stash; the app turns this into a confirmation
    /// carrying the `git stash drop` argv, the way git rm/restore already do.
    ConfirmDropStash {
        label: String,
        args: Vec<String>,
    },
    GitRun {
        title: String,
        args: Vec<String>,
    },
    /// Open a remote connection on the given panel side.
    Connect(usize, RemoteCreds),
    /// Run a user-menu (F2) command template (macros expanded by the app).
    UserCommand(String),
    /// An answer typed into a `%{…}` interactive prompt of a user-menu command.
    MenuPrompt(String),
    /// Kill a process from the process explorer (`force` ⇒ SIGKILL).
    KillProcess {
        pid: i32,
        force: bool,
    },
    /// Delete one large file picked out inside a disk-explorer box.
    DeleteDiskFile(std::path::PathBuf),
    /// Compare the two panels' directories and mark the differing files.
    CompareDirs(CompareMode),
    /// Find files identical between the two panels (by the chosen criteria) and
    /// mark them in both.
    FindDuplicates(DupCriteria),
    /// Open/execute a local file with its default application (confirmed).
    OpenWith(std::path::PathBuf),
    /// Run a local executable file directly in the foreground (confirmed).
    RunProgram(std::path::PathBuf),
    /// Copy a command chosen from the Shell History window into the command
    /// line (without running it).
    RecallCommand(String),
    /// Mount `device` at `path` (disk manager); the app handles create-if-missing.
    Mount {
        device: String,
        path: String,
    },
    /// Create the (missing) mount point and then mount.
    MountCreate {
        device: String,
        path: String,
    },
    /// The user's answer to a permission-denied prompt for a running task.
    PrivilegeAnswer(TaskId, crate::ops::progress::PrivDecision),
    /// Show tab `index` on panel `side` (from the tab picker).
    SelectTab(usize, usize),
    /// Move these paths to the freedesktop trash (the recoverable F8).
    Trash(Vec<VfsPath>),
    /// A sudo password entered for a queued privileged command.
    SudoPassword(String),
    /// A passphrase entered for an encrypted SSH key, to finish a queued connect.
    KeyPassphrase(String),
    /// A sudo password entered to escalate a paused file operation.
    EscalatePassword(String),
    /// A root password (possibly blank) for the network-connections explorer.
    NetworkPassword(String),
    /// Prompt for a path and mount this device node.
    MountDevice(String),
    /// Open the formatter for this device node.
    FormatDevice(String),
    /// Unmount this mount point (the app confirms first if enabled).
    AskUnmount(String),
    /// Unmount this mount point now (confirmed).
    DoUnmount(String),
    /// Flush filesystem buffers for this mount point.
    SyncPath(String),
    /// A format request collected from the formatter dialog (confirm first).
    Format(crate::mount::FormatSpec),
    /// Run the (confirmed) format request.
    DoFormat(crate::mount::FormatSpec),
    /// Jump the viewer to a position (value + how to interpret it).
    ViewerGoto(String, crate::viewer::GotoMode),
    /// A device was chosen in the flash target picker → proceed to confirmation.
    FlashSelected(crate::flash::FlashSpec),
    /// The non-removable danger warning was accepted → final flash confirmation.
    FlashConfirm(crate::flash::FlashSpec),
    /// The flash was confirmed → start writing.
    DoFlash(crate::flash::FlashSpec),
    /// Browse for an image to flash onto this device (disk-manager entry point).
    FlashBrowse(crate::flash::FlashTarget),
    /// An image file was picked in the flash file browser (path + target device).
    FlashBrowsePicked(std::path::PathBuf, crate::flash::FlashTarget),
    /// A sudo password was entered to start a flash.
    FlashPassword(String),
    /// Resume a flash whose abort prompt was dismissed.
    FlashResume,
    /// Really abort the running flash task.
    FlashAbort(TaskId),
    /// Browse for a destination to read this device out to (disk-manager entry).
    ImageBrowse(crate::flash::FlashTarget),
    /// A destination file was chosen in the save dialog → confirm / start.
    ImageSave(crate::flash::ImageSpec),
    /// Imaging was confirmed (e.g. overwrite accepted) → start reading.
    DoImage(crate::flash::ImageSpec),
    /// A sudo password was entered to start imaging.
    ImagePassword(String),
    /// Switch a panel (`side`) to a drive letter (Windows drive picker).
    SetDrive(usize, char),
    /// Open the connect form for `side` with the given protocol (drive picker).
    OpenConnect(usize, Protocol),
    /// Return a panel (`side`) to its last local directory, keeping any open
    /// remote sessions alive (drive picker "Local" button).
    GoLocal(usize),
    /// Switch a panel (`side`) to a mounted volume's mount point (drive picker).
    GoVolume(usize, std::path::PathBuf),
    /// Switch a panel (`side`) to an already-open remote session by id.
    SwitchSession(usize, usize),
    /// Ask (with a Yes/No confirm) to disconnect the remote session with this id.
    AskDisconnectSession(usize),
    /// Confirmed: tear down the remote session with this id.
    DisconnectSession(usize),
    /// Apply a batch rename: each `(source, new name)` pair renames the source
    /// to the new name in its own directory.
    MultiRename(Vec<(VfsPath, String)>),
    /// Compute a checksum of `path` with the chosen algorithm, optionally
    /// comparing against a user-supplied digest (`expected`, empty = none).
    Checksum {
        path: VfsPath,
        kind: crate::util::checksum::ChecksumKind,
        expected: String,
    },
    /// Bring the background transfer with this id back to the foreground (re-open
    /// its progress dialog).
    ForegroundTask(TaskId),
    /// Run an entry chosen from the command palette (Ctrl-P).
    Palette(PaletteAction),
    /// Apply the directory hotlist's result (jump and/or persist edits).
    Hotlist(HotlistOutcome),
    /// Set (or clear, when `pattern` is empty) the persistent listing filter on
    /// panel `side`.
    PanelFilter {
        side: usize,
        pattern: String,
    },
    /// Add this key to the tag page as a new, empty row, ready to be typed
    /// into. The label is what the picker showed it as.
    AddTagKey(lofty::tag::ItemKey, String),
}

/// How the directory-comparison tool decides which files differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareMode {
    /// By name only: mark files present in one panel but not the other.
    Quick,
    /// By size: also mark the larger file when both sizes differ.
    Size,
    /// By content: mark both files when their bytes differ.
    Content,
}

/// Which attributes must match for the "Find duplicates" tool to treat two
/// same-named files as identical. With all of `size`/`date`/`content` off, only
/// the file name is compared.
#[derive(Debug, Clone, Copy)]
pub struct DupCriteria {
    pub size: bool,
    pub date: bool,
    pub content: bool,
    /// Whether the file-name match is case-sensitive (default on).
    pub case_sensitive: bool,
}

/// Values collected by the settings form.
#[derive(Debug, Clone)]
pub struct SettingsValues {
    // -- Appearance --
    pub theme: String,
    pub animation: bool,
    /// Draw per-file-type Nerd Font glyphs in the listing.
    pub nerd_font: bool,
    pub system_status: bool,
    /// Keep the menu bar on the top row even while no menu is open.
    pub menu_bar: bool,
    /// Idle minutes before the screensaver starts; 0 is off.
    pub screensaver_minutes: u16,
    pub screensaver: crate::config::SaverKind,
    // -- Panels --
    /// Number of columns in the Brief view.
    pub brief_columns: usize,
    pub thumb_size: crate::config::ThumbSize,
    /// Which look the panel's 3D view draws.
    pub space3d_style: crate::config::Space3dStyle,
    /// How audio files are drawn.
    pub audio_display: crate::config::AudioDisplay,
    /// Whether the viewer starts playing an audio file when it opens it.
    pub audio_autoplay: bool,
    pub auto_refresh: bool,
    pub space3d_activity: bool,
    pub details_activity: bool,
    /// Left/Right go up / into directories while the command line is empty.
    pub lynx_navigation: bool,
    // -- Programs --
    pub editor: String,
    pub viewer: String,
    pub use_internal_viewer: bool,
    pub use_internal_editor: bool,
    /// Show the shell command line below the panels.
    pub command_prompt: bool,
    /// The shell program; empty = detect it.
    pub shell: String,
    /// Command-line history entries to keep; `None` when the field didn't hold
    /// a number, which leaves the current size alone.
    pub command_history_max: Option<usize>,
    /// Console scrollback lines for shells started from now on; `None` when the
    /// field didn't hold a number, which leaves the current setting alone.
    pub shell_scrollback: Option<usize>,
    // -- Confirmations --
    pub confirm_delete: bool,
    pub confirm_overwrite: bool,
    pub confirm_execute: bool,
    pub confirm_unmount: bool,
    pub confirm_exit: bool,
    pub use_trash: bool,
    // -- Language --
    /// The chosen UI language (a language file's display name).
    pub language: String,
    /// Reshape + bidi-reorder RTL text for display.
    pub reshape_rtl: bool,
    // -- Terminal --
    /// Terminal pixel-graphics preference (`auto|off|kitty|sixel|iterm`).
    pub graphics: String,
    pub truecolor: bool,
    pub strip_trailing_spaces: bool,
}

impl Dialog {
    /// The panel index this dialog should be anchored over (the drive/connection
    /// picker opens over its target panel), or `None` to center on the whole
    /// screen like every other dialog.
    pub fn anchor_panel(&self) -> Option<usize> {
        match self {
            Dialog::Drive(d) => Some(d.side()),
            _ => None,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult {
        match self {
            Dialog::Input(d) => d.handle_key(key),
            Dialog::Confirm(d) => d.handle_key(key),
            Dialog::Progress(d) => d.handle_key(key),
            Dialog::Busy(d) => d.handle_key(key),
            Dialog::Goto(d) => d.handle_key(key),
            Dialog::FlashTarget(d) => d.handle_key(key),
            Dialog::FileBrowser(d) => d.handle_key(key),
            Dialog::ImageSave(d) => d.handle_key(key),
            Dialog::SaveAs(d) => d.handle_key(key),
            Dialog::Drive(d) => d.handle_key(key),
            Dialog::MultiRename(d) => d.handle_key(key),
            Dialog::Message(_) => DialogResult::Cancel, // any key closes
            Dialog::Form(d) => d.handle_key(key),
            Dialog::Select(d) => d.handle_key(key),
            Dialog::SearchReplace(d) => d.handle_key(key),
            Dialog::Find(d) => d.handle_key(key),
            Dialog::UserMenu(d) => d.handle_key(key),
            Dialog::Overwrite(d) => d.handle_key(key),
            Dialog::Compare(d) => d.handle_key(key),
            Dialog::ChecksumResult(d) => d.handle_key(key),
            Dialog::BackgroundOps(d) => d.handle_key(key),
            Dialog::ShellHistory(d) => d.handle_key(key),
            Dialog::CommandPalette(d) => d.handle_key(key),
            Dialog::Hotlist(d) => d.handle_key(key),
            Dialog::SendFile(d) => d.handle_key(key),
            Dialog::Receive(d) => d.handle_key(key),
            Dialog::GitOutput(d) => d.handle_key(key),
            Dialog::SyncPreview(d) => d.handle_key(key),
            Dialog::DirHistory(d) => d.handle_key(key),
            Dialog::TabPicker(d) => d.handle_key(key),
            Dialog::Stash(d) => d.handle_key(key),
            Dialog::GeoMap(d) => d.handle_key(key),
            Dialog::TemplatePicker(d) => d.handle_key(key),
            Dialog::TagKey(d) => d.handle_key(key),
        }
    }

    pub fn render(
        &mut self,
        f: &mut Frame,
        area: Rect,
        theme: &Theme,
        gfx: Option<&mut crate::ui::graphics::Gfx>,
    ) {
        match self {
            Dialog::Input(d) => d.render(f, area, theme, gfx),
            Dialog::Confirm(d) => d.render(f, area, theme, gfx),
            Dialog::Progress(d) => d.render(f, area, theme, gfx),
            Dialog::Busy(d) => d.render(f, area, theme),
            Dialog::Goto(d) => d.render(f, area, theme, gfx),
            Dialog::FlashTarget(d) => d.render(f, area, theme),
            Dialog::FileBrowser(d) => d.render(f, area, theme),
            Dialog::ImageSave(d) => d.render(f, area, theme),
            Dialog::SaveAs(d) => d.render(f, area, theme),
            Dialog::Drive(d) => d.render(f, area, theme, gfx),
            Dialog::MultiRename(d) => d.render(f, area, theme, gfx),
            Dialog::Message(d) => d.render(f, area, theme, gfx),
            Dialog::Form(d) => d.render(f, area, theme, gfx),
            Dialog::Select(d) => d.render(f, area, theme, gfx),
            Dialog::SearchReplace(d) => d.render(f, area, theme, gfx),
            Dialog::Find(d) => d.render(f, area, theme, gfx),
            Dialog::UserMenu(d) => d.render(f, area, theme),
            Dialog::Overwrite(d) => d.render(f, area, theme, gfx),
            Dialog::Compare(d) => d.render(f, area, theme, gfx),
            Dialog::ChecksumResult(d) => d.render(f, area, theme, gfx),
            Dialog::BackgroundOps(d) => d.render(f, area, theme),
            Dialog::ShellHistory(d) => d.render(f, area, theme),
            Dialog::CommandPalette(d) => d.render(f, area, theme),
            Dialog::Hotlist(d) => d.render(f, area, theme),
            Dialog::SendFile(d) => d.render(f, area, theme, gfx),
            Dialog::Receive(d) => d.render(f, area, theme, gfx),
            Dialog::GitOutput(d) => d.render(f, area, theme, gfx),
            Dialog::SyncPreview(d) => d.render(f, area, theme, gfx),
            Dialog::DirHistory(d) => d.render(f, area, theme),
            Dialog::TabPicker(d) => d.render(f, area, theme),
            Dialog::Stash(d) => d.render(f, area, theme),
            Dialog::GeoMap(d) => d.render(f, area, theme, gfx),
            Dialog::TemplatePicker(d) => d.render(f, area, theme),
            Dialog::TagKey(d) => d.render(f, area, theme),
        }
    }

    /// Route a left-click to the active dialog. Confirmation dialogs map the
    /// last button row's left half to OK/Yes and right half to Cancel/No; the
    /// overwrite dialog hit-tests its individual buttons.
    pub fn handle_click(&mut self, area: Rect, col: u16, row: u16) -> DialogResult {
        match self {
            // Precise per-button hit-testing.
            Dialog::GitOutput(d) => return d.handle_click(col, row),
            Dialog::GeoMap(d) => return d.handle_click(col, row),
            Dialog::SyncPreview(d) => return d.handle_click(col, row),
            Dialog::Overwrite(d) => return d.handle_click(col, row),
            Dialog::Compare(d) => return d.handle_click(col, row),
            Dialog::ChecksumResult(d) => return d.handle_click(col, row),
            Dialog::Confirm(d) => {
                let rect = d.box_rect(area);
                return d.handle_click(rect, col, row);
            }
            // Any click dismisses a message box or the send/receive dialogs.
            Dialog::Message(_) | Dialog::SendFile(_) | Dialog::Receive(_) => {
                return DialogResult::Cancel;
            }
            // The progress dialog hit-tests its buttons: a backgroundable transfer
            // has "To background"/"Abort", and an indeterminate scan has "Abort".
            // A plain determinate dialog has no clickable buttons, so a stray click
            // can't cancel it.
            Dialog::Progress(d) => return d.handle_click(col, row),
            // The busy spinner can't be dismissed at all.
            Dialog::Busy(_) => return DialogResult::None,
            // The Goto dialog hit-tests its radios and OK/Cancel buttons.
            Dialog::Goto(d) => return d.handle_click(area, col, row),
            // The flash dialogs hit-test their scrolling lists.
            Dialog::FlashTarget(d) => return d.handle_click(area, col, row),
            Dialog::FileBrowser(d) => return d.handle_click(area, col, row),
            Dialog::ImageSave(d) => return d.handle_click(area, col, row),
            Dialog::SaveAs(d) => return d.handle_click(area, col, row),
            Dialog::Drive(d) => return d.handle_click(area, col, row),
            Dialog::MultiRename(d) => return d.handle_click(area, col, row),
            Dialog::Find(d) => return d.handle_click(area, col, row),
            Dialog::Select(d) => return d.handle_click(area, col, row),
            Dialog::UserMenu(d) => return d.handle_click(area, col, row),
            Dialog::ShellHistory(d) => return d.handle_click(area, col, row),
            Dialog::DirHistory(d) => return d.handle_click(area, col, row),
            Dialog::TabPicker(d) => return d.handle_click(area, col, row),
            Dialog::Stash(d) => return d.handle_click(area, col, row),
            Dialog::TemplatePicker(d) => return d.handle_click(area, col, row),
            Dialog::TagKey(d) => return d.handle_click(area, col, row),
            Dialog::CommandPalette(d) => return d.handle_click(area, col, row),
            Dialog::Hotlist(d) => return d.handle_click(area, col, row),
            Dialog::BackgroundOps(d) => return d.handle_click(area, col, row),
            // The connect form's history chevron/dropdown and the Choice
            // dropdowns take clicks first.
            Dialog::Form(d) => {
                if let Some(res) = d.click_dropdown(col, row) {
                    return res;
                }
                if let Some(res) = d.click_choice(area, col, row) {
                    return res;
                }
                // Settings' tab strip. After the dropdowns, so a click on a tab
                // while a list is open only closes the list.
                if let Some(res) = d.click_tab(area, col, row) {
                    return res;
                }
                // A click on a text field focuses it (placing the caret) and a
                // click on a checkbox toggles it.
                if let Some(res) = d.click_field(area, col, row) {
                    return res;
                }
                // A click on the OK/Cancel button row: focus that button first so
                // the synthetic Enter/Esc submits or cancels the form instead of
                // acting on the currently-focused field (e.g. opening a dropdown).
                let rect = d.outer_rect(area);
                let in_box = col >= rect.x
                    && col < rect.x + rect.width
                    && row >= rect.y
                    && row < rect.y + rect.height;
                let button_row = rect.y + rect.height.saturating_sub(2);
                if in_box && row == button_row {
                    let primary = col < rect.x + rect.width / 2;
                    d.focus_button(primary);
                    let code = if primary { KeyCode::Enter } else { KeyCode::Esc };
                    return self.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
                }
            }
            // A click on a text field / radio / checkbox is handled here; the
            // OK/Cancel button row falls through to the generic handler below.
            Dialog::Input(d) => {
                if let Some(res) = d.click_field(area, col, row) {
                    return res;
                }
            }
            Dialog::SearchReplace(d) => {
                if let Some(res) = d.click_field(area, col, row) {
                    return res;
                }
            }
        }

        let Some(rect) = self.click_bounds(area) else {
            return DialogResult::None;
        };
        // Ignore clicks outside the dialog box.
        if col < rect.x || col >= rect.x + rect.width || row < rect.y || row >= rect.y + rect.height
        {
            return DialogResult::None;
        }
        // The action buttons sit on the dialog's last interior row.
        let last = rect.y + rect.height.saturating_sub(2);
        if row != last {
            return DialogResult::None;
        }
        let mid = rect.x + rect.width / 2;
        let primary = col < mid;
        // OK == Enter, Cancel == Esc for the input/form/search/find dialogs.
        let code = if primary { KeyCode::Enter } else { KeyCode::Esc };
        self.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Route a mouse-wheel scroll to dialogs with a scrollable region. `delta` is
    /// in rows (positive = down). Returns `None` for dialogs that don't scroll.
    pub fn handle_scroll(&mut self, delta: isize) -> DialogResult {
        match self {
            Dialog::MultiRename(d) => {
                d.handle_scroll(delta);
            }
            // Scroll an open Choice dropdown's highlight (settings theme/language).
            Dialog::Form(d) => {
                d.scroll_choice(delta);
            }
            Dialog::CommandPalette(d) => {
                return d.handle_scroll(delta);
            }
            Dialog::GitOutput(d) => {
                return d.handle_scroll(delta);
            }
            Dialog::SyncPreview(d) => {
                return d.handle_scroll(delta);
            }
            Dialog::DirHistory(d) => {
                return d.handle_scroll(delta);
            }
            Dialog::TabPicker(d) => {
                return d.handle_scroll(delta);
            }
            Dialog::Stash(d) => {
                return d.handle_scroll(delta);
            }
            Dialog::TemplatePicker(d) => {
                return d.handle_scroll(delta);
            }
            Dialog::TagKey(d) => {
                return d.handle_scroll(delta);
            }
            _ => {}
        }
        DialogResult::None
    }

    /// The centered bounding box of dialogs whose buttons live on the last row.
    /// `None` for dialogs handled specially or that ignore clicks.
    fn click_bounds(&self, area: Rect) -> Option<Rect> {
        let aw = area.width;
        let r = match self {
            Dialog::Input(_) => centered(area, 60u16.min(aw.saturating_sub(4)), 7),
            Dialog::Form(d) => d.outer_rect(area),
            Dialog::SearchReplace(d) => {
                centered(area, 64u16.min(aw.saturating_sub(2)), if d.replace { 14 } else { 12 })
            }
            _ => return None,
        };
        Some(r)
    }
}

#[cfg(test)]
mod tests;
