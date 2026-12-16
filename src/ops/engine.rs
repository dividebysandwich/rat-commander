//! The file-operation engine: streaming copy / move / delete across any VFS
//! backends, with progress reporting and cooperative cancellation.

use super::cancel::CancelToken;
use super::progress::{
    ConflictInfo, CopyAction, DeniedInfo, OverwriteDecision, OverwriteRule, PrivDecision,
    ProgressUpdate, TaskId, TaskOutcome, TaskReply,
};
use super::sync::SyncStep;
use super::{OpKind, OpRequest};
use crate::util::async_bridge::AppSender;
use crate::util::{Error, Result};
use crate::vfs::{BoxWrite, Vfs, VfsEntry, VfsKind, VfsPath, WriteMeta};
use futures::future::BoxFuture;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant};

const CHUNK: usize = 64 * 1024;

/// Why a synchronize step was not carried out (see `execute_sync`).
const CHANGED_SINCE_PREVIEW: &str = "changed since the preview";
const EMIT_INTERVAL: Duration = Duration::from_millis(33);

/// Run an operation to completion, returning the outcome. Always emits a final
/// progress snapshot via the channel before returning.
pub async fn run(
    id: TaskId,
    req: OpRequest,
    tx: AppSender,
    cancel: CancelToken,
    reply_rx: mpsc::Receiver<TaskReply>,
) -> TaskOutcome {
    let verb = match req.kind {
        OpKind::Copy => "Copying",
        OpKind::Move => "Moving",
        OpKind::Delete => "Deleting",
        OpKind::Trash => "Trashing",
        OpKind::Sync => "Synchronizing",
    };
    let mut engine = Engine {
        id,
        verb,
        tx,
        cancel,
        reply_rx,
        // Start with an "overwrite all" policy when confirmation is disabled, so
        // conflicts resolve silently instead of prompting.
        policy: req.overwrite_all.then_some(OverwriteRule::All),
        skip_empty: false,
        priv_policy: None,
        files_total: 0,
        files_done: 0,
        total_total: 0,
        total_done: 0,
        file_total: 0,
        file_done: 0,
        current_name: String::new(),
        last_emit: Instant::now(),
        skipped: Vec::new(),
        // Only a move (and a trash across filesystems) deletes what it copied.
        log_copied: matches!(req.kind, OpKind::Move | OpKind::Trash),
        copied: Vec::new(),
        temp_seq: 0,
    };

    match engine.execute(&req).await {
        Ok(()) if engine.skipped.is_empty() => TaskOutcome::Done,
        Ok(()) => TaskOutcome::Skipped(engine.skipped),
        Err(Error::Cancelled) => TaskOutcome::Cancelled,
        Err(e) => TaskOutcome::Failed(e.to_string()),
    }
}

struct Engine {
    id: TaskId,
    verb: &'static str,
    tx: AppSender,
    cancel: CancelToken,
    /// Receives the user's answer to an overwrite prompt.
    reply_rx: mpsc::Receiver<TaskReply>,
    /// Global overwrite rule once the user picks "...all files"; `None` = ask.
    policy: Option<OverwriteRule>,
    /// Never overwrite a destination with a zero-length source.
    skip_empty: bool,
    /// Standing answer to permission denials once the user picks an "...all"
    /// option; `None` = ask each time.
    priv_policy: Option<PrivDecision>,
    files_total: u64,
    files_done: u64,
    total_total: u64,
    total_done: u64,
    file_total: u64,
    file_done: u64,
    current_name: String,
    last_emit: Instant,
    /// What was left out and why (see [`TaskOutcome::Skipped`]).
    skipped: Vec<String>,
    /// Whether `copy_tree` records what it copied (in `copied`).
    log_copied: bool,
    /// The sources `copy_tree` actually copied, each with whether it is a
    /// directory, in an order they can be removed in (a directory after
    /// everything in it). A move deletes exactly these afterwards — not
    /// whatever the source holds by then, which would take files that were
    /// skipped, or that appeared while the copy ran, with it.
    copied: Vec<(VfsPath, bool)>,
    /// Numbers the temporary files of [`Engine::replace_file`].
    temp_seq: u64,
}

impl Engine {
    /// Note an item left out, for the report at the end. `reason` is an English
    /// source string, translated here; `detail` (an error) is appended as is.
    fn note_skipped(&mut self, path: &VfsPath, reason: &str, detail: Option<String>) {
        let reason = crate::l10n::tr(reason);
        self.skipped.push(match detail {
            Some(d) => format!("{} — {reason}: {d}", path.display()),
            None => format!("{} — {reason}", path.display()),
        });
    }

    async fn execute(&mut self, req: &OpRequest) -> Result<()> {
        // A sync plan already knows its sizes, so it needs no pre-scan walk —
        // the totals come straight off the steps.
        if req.kind == OpKind::Sync {
            return self.execute_sync(req).await;
        }
        // Pre-scan to compute totals for the progress bars.
        for src in &req.sources {
            self.scan(&req.src_fs, src).await?;
        }
        self.emit(true);

        match req.kind {
            // Handled above; kept exhaustive so a new kind must be considered.
            OpKind::Sync => unreachable!("dispatched before the pre-scan"),
            OpKind::Delete => {
                for src in &req.sources {
                    self.check_cancel()?;
                    self.delete_tree(&req.src_fs, src.clone()).await?;
                }
            }
            OpKind::Trash => {
                for src in &req.sources {
                    self.check_cancel()?;
                    self.trash_tree(&req.src_fs, src.clone()).await?;
                }
            }
            OpKind::Copy | OpKind::Move => {
                let dst_fs = req
                    .dst_fs
                    .clone()
                    .ok_or_else(|| Error::other("destination backend missing"))?;
                let dst_dir = req
                    .dst_dir
                    .clone()
                    .ok_or_else(|| Error::other("destination directory missing"))?;
                let is_move = matches!(req.kind, OpKind::Move);
                let same_backend = Arc::ptr_eq(&req.src_fs, &dst_fs);

                for src in &req.sources {
                    self.check_cancel()?;
                    // A rename supplies the target name as a mask — a plain name
                    // for the one source it was typed for, or one carrying a `*`
                    // that stands for each source's own name. Without one, the
                    // source keeps its name inside the destination directory.
                    let dst = match &req.dst_name {
                        Some(mask) => dst_dir.join(super::expand_name_mask(mask, &src.file_name())),
                        None => dst_dir.join(src.file_name()),
                    };

                    // Refuse to copy/move something onto itself or into one of
                    // its own subdirectories (which would truncate the file or
                    // recurse forever). Skip the source entirely.
                    // The same once symlinks are followed: a destination folder
                    // that is a link back to the source's own folder (or into
                    // the source directory) names the very same file.
                    if same_backend
                        && (is_self_or_descendant(&dst, src) || lands_on_itself(src, &dst).await)
                    {
                        self.note_skipped(&dst, "the destination is the source itself", None);
                        continue;
                    }

                    // Fast path: intra-backend move via rename. Skip it when the
                    // destination already exists so the copy path's overwrite
                    // prompt can run instead of silently clobbering/merging.
                    let dst_exists = dst_fs.stat(&dst).await.is_ok();
                    if is_move && same_backend && !dst_exists && dst_fs.capabilities().server_rename
                    {
                        // Count the subtree before it is renamed away so the
                        // progress counters stay consistent.
                        let mut files = 0u64;
                        let mut bytes = 0u64;
                        let _ = count_tree(&req.src_fs, src, &mut files, &mut bytes).await;
                        match req.src_fs.rename(src, &dst).await {
                            Ok(()) => {
                                self.files_done += files;
                                self.total_done += bytes;
                                self.emit(true);
                                continue;
                            }
                            Err(_) => { /* fall back to copy+delete (e.g. cross-device) */ }
                        }
                    }

                    let mark = self.copied.len();
                    self.copy_tree(&req.src_fs, src.clone(), &dst_fs, dst).await?;
                    // Remove exactly what was copied: a file skipped (at an
                    // overwrite conflict, a refusal, …) stays put, as does one
                    // that appeared in the source while the copy ran, and a
                    // directory goes only once nothing is left in it.
                    if is_move {
                        self.delete_copied(&req.src_fs, mark).await?;
                    }
                }
            }
        }

        self.emit(true);
        Ok(())
    }

    /// Run a directory-sync plan. Each step names its own source and destination
    /// and the side it acts on, so a two-way plan copies in both directions
    /// within this one task — one progress bar, one Abort, one "To background".
    ///
    /// The steps arrive already ordered (clash-deletes, mkdirs, copies, then
    /// extraneous deletes — see [`sync::plan`](super::sync::plan)), so this just
    /// walks them in order and reuses the ordinary copy/delete paths, which brings
    /// the overwrite policy, cancellation and progress with them.
    async fn execute_sync(&mut self, req: &OpRequest) -> Result<()> {
        let dst_fs =
            req.dst_fs.clone().ok_or_else(|| Error::other("destination backend missing"))?;
        // Side 0 is the source panel's backend, side 1 the destination's.
        let fs_of = |side: usize| if side == 0 { req.src_fs.clone() } else { dst_fs.clone() };

        // Totals come from the plan: copies contribute their bytes, and a delete
        // contributes the files it will remove (`delete_tree` counts those as it
        // goes, so they must be in the total for the bar to reach 100%).
        for step in &req.steps {
            match step {
                SyncStep::Copy { size, .. } => {
                    self.files_total += 1;
                    self.total_total += size;
                }
                SyncStep::Delete { files, .. } => self.files_total += files,
                SyncStep::MkDir { .. } => {}
            }
        }
        self.emit(true);

        for step in &req.steps {
            self.check_cancel()?;
            match step {
                SyncStep::MkDir { side, path, .. } => {
                    // Best-effort: an existing directory is exactly what we want.
                    let _ = fs_of(*side).mkdir(path).await;
                }
                SyncStep::Copy { from, src, dst, rel, size, expect } => {
                    let (src_fs, dst_fs) = (fs_of(*from), fs_of(1 - *from));
                    self.current_name = rel.clone();
                    // The preview may have sat open a while: a destination
                    // that appeared or changed since then is not what the user
                    // agreed to overwrite, so it is left alone (and listed).
                    let now = dst_fs.stat(dst).await.ok();
                    let as_previewed = match (expect, &now) {
                        (None, now) => now.is_none(),
                        // Gone since: there is nothing left to overwrite.
                        (Some(_), None) => true,
                        (Some(then), Some(now)) => super::sync::unchanged(then, now),
                    };
                    if !as_previewed {
                        self.note_skipped(dst, CHANGED_SINCE_PREVIEW, None);
                        self.files_done += 1;
                        self.total_done += size;
                        self.emit(true);
                        continue;
                    }
                    // The plan creates directories it knows about, but a parent
                    // can still be missing when the destination changed under us.
                    if let Some(parent) = dst.parent() {
                        let _ = dst_fs.mkdir(&parent).await;
                    }
                    let copied = self.copy_tree(&src_fs, src.clone(), &dst_fs, dst.clone()).await?;
                    // Give the copy its source's timestamp, so the next run sees
                    // the two as identical instead of copying it again forever
                    // (and, two-way, bouncing it back). Best-effort: a backend
                    // that can't set times just gets re-synced next time.
                    if copied
                        && let Ok(meta) = src_fs.stat(src).await
                        && let Some(mtime) = meta.mtime
                    {
                        let _ = dst_fs.set_mtime(dst, mtime).await;
                    }
                }
                SyncStep::Delete { side, path, expect, planned, .. } => {
                    self.delete_planned(&fs_of(*side), path, expect, planned).await?;
                }
            }
        }
        self.emit(true);
        Ok(())
    }

    /// Recursively accumulate file count and byte totals.
    fn scan<'a>(
        &'a mut self,
        fs: &'a Arc<dyn Vfs>,
        path: &'a VfsPath,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let entry = fs.stat(path).await?;
            match entry.kind {
                VfsKind::Dir => {
                    for child in fs.read_dir(path).await? {
                        // A link listed as a link is one item, whatever a
                        // backend's stat makes of it (see `delete_tree`).
                        if child.kind == VfsKind::Symlink {
                            self.files_total += 1;
                            continue;
                        }
                        let cp = path.join(&child.name);
                        self.scan(fs, &cp).await?;
                    }
                }
                _ => {
                    self.files_total += 1;
                    self.total_total += entry.size;
                }
            }
            Ok(())
        })
    }

    /// Copy `src` onto `dst` (recursively for a directory). Returns whether the
    /// whole subtree was actually written to the destination — `false` if any
    /// file was skipped at an overwrite conflict. A caller performing a *move*
    /// must only delete the source when this is `true`, so a skipped file is
    /// never removed without a copy having been made.
    fn copy_tree<'a>(
        &'a mut self,
        src_fs: &'a Arc<dyn Vfs>,
        src: VfsPath,
        dst_fs: &'a Arc<dyn Vfs>,
        dst: VfsPath,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            self.check_cancel()?;
            let entry = src_fs.stat(&src).await?;
            match entry.kind {
                VfsKind::Dir => {
                    // Create destination directory (ignore "already exists").
                    // A permission denial here is worth asking about, though:
                    // otherwise every file inside would ask separately.
                    if let Err(e) = dst_fs.mkdir(&dst).await
                        && e.is_permission_denied()
                        && dst_fs.stat(&dst).await.is_err()
                    {
                        let escalatable = Self::escalatable(&[&dst]);
                        if self.resolve_denied(&dst, escalatable).await? {
                            crate::priv_ops::mkdir(dst.as_path()).await?;
                        } else {
                            // Skipped: with no directory to copy into, none of
                            // its contents can be copied either. Count them as
                            // handled and report the subtree as not copied, so a
                            // move keeps every file of it.
                            let (mut files, mut bytes) = (0u64, 0u64);
                            let _ = count_tree(src_fs, &src, &mut files, &mut bytes).await;
                            self.files_done += files;
                            self.total_done += bytes;
                            self.emit(true);
                            return Ok(false);
                        }
                    }
                    // The directory is fully copied only if every child was.
                    let mut all_copied = true;
                    for child in src_fs.read_dir(&src).await? {
                        let cs = src.join(&child.name);
                        let cd = dst.join(&child.name);
                        all_copied &= self.copy_tree(src_fs, cs, dst_fs, cd).await?;
                    }
                    // Listed after its contents; a move removes it only if it
                    // ends up empty.
                    self.record_copied(&src, true);
                    Ok(all_copied)
                }
                VfsKind::Symlink => {
                    // Recreate the link if the destination backend supports it;
                    // only report success (safe to remove the source) if it took.
                    let result = match &entry.symlink_target {
                        Some(target) => dst_fs.symlink(target, &dst).await,
                        None => Err(Error::other("the link's target cannot be read")),
                    };
                    match &result {
                        Ok(()) => self.record_copied(&src, false),
                        Err(e) => self.note_skipped(
                            &src,
                            "symbolic link not created",
                            Some(e.to_string()),
                        ),
                    }
                    self.files_done += 1;
                    self.emit(true);
                    Ok(result.is_ok())
                }
                _ if entry.is_special() => {
                    // A pipe, device or socket has no content to copy; reading
                    // one would hang or never end. Leave it (and, for a move,
                    // its source) where it is.
                    self.note_skipped(
                        &src,
                        "special file (pipe, device or socket) not copied",
                        None,
                    );
                    self.files_done += 1;
                    self.emit(true);
                    Ok(false)
                }
                _ => {
                    // Resolve a conflict if the destination file already exists.
                    let existing = dst_fs.stat(&dst).await;
                    let existed = existing.is_ok();
                    let action = match existing {
                        // The destination is the source file itself, reached
                        // through a symlink or a hard link: writing it would
                        // truncate the very file being read.
                        Ok(_) if lands_on_itself(&src, &dst).await => {
                            self.note_skipped(&dst, "the destination is the source itself", None);
                            CopyAction::Skip
                        }
                        Ok(dst_entry) => {
                            self.resolve_conflict(&src, &entry, &dst, &dst_entry).await?
                        }
                        Err(_) => CopyAction::Overwrite, // no existing file
                    };
                    match action {
                        CopyAction::Skip => {
                            // Count it as handled so the totals stay consistent,
                            // but report that nothing was written (don't delete it).
                            self.files_done += 1;
                            self.total_done += entry.size;
                            self.emit(true);
                            Ok(false)
                        }
                        // Whether the file was written: a permission refusal
                        // answered with Skip writes nothing, and a move must
                        // then keep its source.
                        // Replacing a file goes through a temporary copy where
                        // the backend can rename one into place (see
                        // `replace_file`).
                        CopyAction::Overwrite if existed => {
                            let written =
                                self.replace_file(src_fs, &src, &entry, dst_fs, &dst).await?;
                            if written {
                                self.record_copied(&src, false);
                            }
                            Ok(written)
                        }
                        CopyAction::Overwrite | CopyAction::Append => {
                            let written = self
                                .copy_file(
                                    src_fs,
                                    &src,
                                    dst_fs,
                                    &dst,
                                    entry.size,
                                    entry.mode,
                                    entry.mtime,
                                    action == CopyAction::Append,
                                )
                                .await?;
                            if written {
                                self.record_copied(&src, false);
                            }
                            Ok(written)
                        }
                    }
                }
            }
        })
    }

    /// Ask the UI (or apply the standing policy) how to handle an existing
    /// destination file. Returns `Err(Cancelled)` if the user aborts.
    async fn resolve_conflict(
        &mut self,
        src: &VfsPath,
        new: &VfsEntry,
        dst: &VfsPath,
        old: &VfsEntry,
    ) -> Result<CopyAction> {
        let decide = |rule: OverwriteRule, skip_empty: bool| -> CopyAction {
            if skip_empty && new.size == 0 {
                CopyAction::Skip
            } else if rule.should_overwrite(new.size, new.mtime, old.size, old.mtime) {
                CopyAction::Overwrite
            } else {
                CopyAction::Skip
            }
        };

        if self.skip_empty && new.size == 0 {
            return Ok(CopyAction::Skip);
        }
        if let Some(rule) = self.policy {
            return Ok(decide(rule, self.skip_empty));
        }

        // Pause and ask the UI.
        let info = ConflictInfo {
            id: self.id,
            name: src.file_name(),
            new_path: src.display(),
            new_size: new.size,
            new_mtime: new.mtime,
            old_path: dst.display(),
            old_size: old.size,
            old_mtime: old.mtime,
        };
        if self.tx.send(crate::app::event::AppEvent::Conflict(info)).await.is_err() {
            return Err(Error::Cancelled);
        }
        match self.await_reply().await {
            Some(TaskReply::Overwrite(OverwriteDecision::OverwriteOnce)) => {
                Ok(CopyAction::Overwrite)
            }
            Some(TaskReply::Overwrite(OverwriteDecision::SkipOnce)) => Ok(CopyAction::Skip),
            Some(TaskReply::Overwrite(OverwriteDecision::AppendOnce)) => Ok(CopyAction::Append),
            Some(TaskReply::Overwrite(OverwriteDecision::Policy { rule, skip_empty })) => {
                self.policy = Some(rule);
                self.skip_empty |= skip_empty;
                Ok(decide(rule, self.skip_empty))
            }
            // An answer to a different question means the UI and the engine are
            // out of step; abort rather than guess.
            Some(TaskReply::Overwrite(OverwriteDecision::Abort))
            | Some(TaskReply::Privilege(_))
            | None => Err(Error::Cancelled),
        }
    }

    /// Ask the UI what to do about a permission-denied step, or apply the
    /// standing policy. Returns `true` when the caller should retry the step
    /// with elevated privileges, `false` to skip it.
    ///
    /// This reuses the same pause-and-ask channel as the overwrite prompt, so a
    /// denial stops the operation *at that file* rather than failing the whole
    /// run — which also gives the engine the per-file skip it never had.
    async fn resolve_denied(&mut self, path: &VfsPath, escalatable: bool) -> Result<bool> {
        if let Some(policy) = self.priv_policy {
            return match policy {
                PrivDecision::EscalateAll => Ok(escalatable),
                PrivDecision::SkipAll => Ok(false),
                // The one-shot answers are never stored as a policy.
                _ => Ok(false),
            };
        }

        let info = DeniedInfo { id: self.id, path: path.display(), verb: self.verb, escalatable };
        if self.tx.send(crate::app::event::AppEvent::PermissionDenied(info)).await.is_err() {
            return Err(Error::Cancelled);
        }
        match self.await_reply().await {
            Some(TaskReply::Privilege(PrivDecision::Escalate)) => Ok(escalatable),
            Some(TaskReply::Privilege(PrivDecision::Skip)) => Ok(false),
            Some(TaskReply::Privilege(PrivDecision::EscalateAll)) => {
                self.priv_policy = Some(PrivDecision::EscalateAll);
                Ok(escalatable)
            }
            Some(TaskReply::Privilege(PrivDecision::SkipAll)) => {
                self.priv_policy = Some(PrivDecision::SkipAll);
                Ok(false)
            }
            Some(TaskReply::Privilege(PrivDecision::Abort))
            | Some(TaskReply::Overwrite(_))
            | None => Err(Error::Cancelled),
        }
    }

    /// Wait for the UI's answer to a prompt — or for Abort, which must be able
    /// to stop a transfer even while it waits on a question that never got
    /// shown or answered. `None` (treated as abort) for either way out.
    async fn await_reply(&mut self) -> Option<TaskReply> {
        tokio::select! {
            reply = self.reply_rx.recv() => reply,
            _ = self.cancel.cancelled() => None,
        }
    }

    /// Deal with a failed delete step: pass non-permission errors straight
    /// through, and for a denial ask whether to retry it as root or skip it.
    async fn handle_denied(&mut self, e: &Error, path: &VfsPath, is_dir: bool) -> Result<()> {
        if !e.is_permission_denied() {
            return Err(Error::other(e.to_string()));
        }
        let escalatable = Self::escalatable(&[path]);
        if self.resolve_denied(path, escalatable).await? {
            if is_dir {
                crate::priv_ops::remove_dir(path.as_path()).await?;
            } else {
                crate::priv_ops::remove_file(path.as_path()).await?;
            }
        }
        Ok(())
    }

    /// Whether a failure on these paths is one `sudo` could actually fix.
    /// Only real local files qualify: no amount of privilege changes what an
    /// SFTP server or a `.zip` will let us do.
    fn escalatable(paths: &[&VfsPath]) -> bool {
        cfg!(unix) && paths.iter().all(|p| p.is_plain_local())
    }

    /// Copy one file, and if the filesystem refuses on permissions, ask the user
    /// whether to retry it as root, skip it, or abort. Returns whether the file
    /// was written (`false` when skipped), which decides whether a move may
    /// delete its source.
    ///
    /// Skipping still counts the file towards the totals, so the progress bar
    /// stays honest and the operation runs to the end instead of dying on the
    /// first unreadable file the way it used to.
    #[allow(clippy::too_many_arguments)]
    async fn copy_file(
        &mut self,
        src_fs: &Arc<dyn Vfs>,
        src: &VfsPath,
        dst_fs: &Arc<dyn Vfs>,
        dst: &VfsPath,
        size: u64,
        mode: Option<u32>,
        mtime: Option<std::time::SystemTime>,
        append: bool,
    ) -> Result<bool> {
        let attempt =
            self.copy_file_inner(src_fs, src, dst_fs, dst, size, mode, mtime, append).await;
        let Err(e) = attempt else {
            return Ok(true);
        };
        if !e.is_permission_denied() {
            return Err(e);
        }
        let escalatable = Self::escalatable(&[src, dst]);
        let written = self.resolve_denied(dst, escalatable).await?;
        if written {
            crate::priv_ops::copy_file(src.as_path(), dst.as_path()).await?;
        }
        // Escalated or skipped, this file is dealt with either way.
        self.files_done += 1;
        self.total_done += size.saturating_sub(self.file_done);
        self.file_done = 0;
        self.emit(true);
        Ok(written)
    }

    #[allow(clippy::too_many_arguments)]
    async fn copy_file_inner(
        &mut self,
        src_fs: &Arc<dyn Vfs>,
        src: &VfsPath,
        dst_fs: &Arc<dyn Vfs>,
        dst: &VfsPath,
        size: u64,
        mode: Option<u32>,
        mtime: Option<std::time::SystemTime>,
        append: bool,
    ) -> Result<()> {
        self.current_name = src.file_name();
        self.file_total = size;
        self.file_done = 0;
        self.emit(true);

        let mut reader = src_fs.open_read(src).await?;
        let meta = WriteMeta { size_hint: Some(size), mode, mtime: None, append };
        let mut writer = match dst_fs.open_write(dst, meta).await {
            Ok(w) => w,
            Err(e) => return Err(e),
        };

        let mut buf = vec![0u8; CHUNK];
        loop {
            if self.cancel.is_cancelled() {
                discard_partial(writer, dst_fs, dst, append).await;
                return Err(Error::Cancelled);
            }
            // A read failure mid-copy (e.g. a dropped remote read) must not leave a
            // truncated destination behind, same as the cancel/write paths.
            let n = match reader.read(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    discard_partial(writer, dst_fs, dst, append).await;
                    return Err(e.into());
                }
            };
            if n == 0 {
                break;
            }
            if let Err(e) = writer.write_all(&buf[..n]).await {
                discard_partial(writer, dst_fs, dst, append).await;
                return Err(e.into());
            }
            self.file_done += n as u64;
            self.total_done += n as u64;
            self.emit(false);
        }
        // shutdown() flushes AND closes — required so remote/buffering writers
        // (SFTP File, FTP/SCP CollectWriter) actually finalize the upload. A
        // failure here means the upload didn't commit, so drop the partial too.
        if let Err(e) = writer.shutdown().await {
            discard_partial(writer, dst_fs, dst, append).await;
            return Err(e.into());
        }
        drop(writer);

        // Best-effort: give the copy its source's timestamp, like `cp -p`.
        // Appending is excluded: the destination genuinely changed just now.
        // Done *before* the chmod below, because a read-only source mode would
        // otherwise stop a backend that needs a write-open to set the time.
        if let (Some(t), false) = (mtime, append) {
            let _ = dst_fs.set_mtime(dst, t).await;
        }

        // Best-effort: preserve permissions.
        if let Some(m) = mode {
            let _ = dst_fs.set_permissions(dst, m).await;
        }

        self.files_done += 1;
        self.emit(true);
        Ok(())
    }

    fn delete_tree<'a>(
        &'a mut self,
        fs: &'a Arc<dyn Vfs>,
        path: VfsPath,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.check_cancel()?;
            let entry = fs.stat(&path).await?;
            match entry.kind {
                VfsKind::Dir => {
                    for child in fs.read_dir(&path).await? {
                        let cp = path.join(&child.name);
                        // A symlink is removed as itself and never descended
                        // into — even if this backend's stat were to follow it
                        // and call it a directory, which would delete the
                        // contents of whatever it points to.
                        if child.kind == VfsKind::Symlink {
                            self.remove_leaf(fs, &cp).await?;
                        } else {
                            self.delete_tree(fs, cp).await?;
                        }
                    }
                    if let Err(e) = fs.remove_dir(&path).await {
                        // A directory whose children were skipped is simply not
                        // empty; report the refusal the same way either way.
                        self.handle_denied(&e, &path, true).await?;
                    }
                }
                _ => self.remove_leaf(fs, &path).await?,
            }
            Ok(())
        })
    }

    /// Overwrite the existing file `dst` with `src`. Written in place, a copy
    /// that fails or is cancelled partway would lose the old file and leave
    /// half of the new one — so where the backend can rename, the new content
    /// goes into a hidden temporary file beside `dst` first and is renamed over
    /// it only once complete; until then the old file is untouched. (The
    /// rename also replaces a symlink at `dst` rather than writing through it
    /// into the file it points to.) Where no temporary file can be made there
    /// — a backend that cannot rename, a folder that refuses new files, a name
    /// too long — it is overwritten in place as before. Returns whether the
    /// file was written, as [`Engine::copy_file`] does.
    async fn replace_file(
        &mut self,
        src_fs: &Arc<dyn Vfs>,
        src: &VfsPath,
        entry: &VfsEntry,
        dst_fs: &Arc<dyn Vfs>,
        dst: &VfsPath,
    ) -> Result<bool> {
        let caps = dst_fs.capabilities();
        let temp = match dst.parent() {
            Some(parent) if caps.server_rename && !caps.atomic_write => {
                self.temp_seq += 1;
                let name = format!(".{}.rc-{}-{}.part", dst.file_name(), self.id, self.temp_seq);
                Some(parent.join(&name))
            }
            _ => None,
        };
        // Can a file be made there at all? (Created empty; the copy refills it.)
        let temp = match temp {
            Some(t) => match dst_fs.open_write(&t, WriteMeta::default()).await {
                Ok(mut w) => {
                    if w.shutdown().await.is_ok() {
                        Some(t)
                    } else {
                        drop(w);
                        let _ = dst_fs.remove_file(&t).await;
                        None
                    }
                }
                Err(_) => None,
            },
            None => None,
        };
        let Some(temp) = temp else {
            return self
                .copy_file(src_fs, src, dst_fs, dst, entry.size, entry.mode, entry.mtime, false)
                .await;
        };
        let written = self
            .copy_file(src_fs, src, dst_fs, &temp, entry.size, entry.mode, entry.mtime, false)
            .await;
        match written {
            Ok(true) => {}
            other => {
                // Failed, cancelled or skipped: drop the temporary file; the
                // old one was never touched.
                let _ = dst_fs.remove_file(&temp).await;
                return other;
            }
        }
        if dst_fs.rename(&temp, dst).await.is_ok() {
            return Ok(true);
        }
        // Some servers (SFTP v3, many FTP servers) will not rename over an
        // existing file: remove it first. Only now is the old file given up,
        // and the new one is complete.
        let retried = match dst_fs.remove_file(dst).await {
            Ok(()) => dst_fs.rename(&temp, dst).await,
            Err(e) => Err(e),
        };
        match retried {
            Ok(()) => Ok(true),
            Err(e) => Err(Error::other(format!(
                "cannot put the new {} in place ({e}); it was left as {}",
                dst.display(),
                temp.display()
            ))),
        }
    }

    /// Carry out a sync delete: remove `path` — and for a directory, what the
    /// preview saw inside it — but only what is still as the preview saw it.
    /// A file modified since is kept, as is one added since (it was never in
    /// the plan) and the directories holding them; each is listed as skipped.
    async fn delete_planned(
        &mut self,
        fs: &Arc<dyn Vfs>,
        path: &VfsPath,
        expect: &super::sync::SyncEntry,
        planned: &[(String, super::sync::SyncEntry)],
    ) -> Result<()> {
        self.check_cancel()?;
        let Ok(now) = fs.stat(path).await else {
            // Already gone.
            self.files_done += if expect.is_dir { planned.len() as u64 } else { 1 };
            return Ok(());
        };
        if !super::sync::unchanged(expect, &now) {
            self.note_skipped(path, CHANGED_SINCE_PREVIEW, None);
            self.files_done += if expect.is_dir { planned.len() as u64 } else { 1 };
            return Ok(());
        }
        if !expect.is_dir {
            return self.remove_leaf(fs, path).await;
        }
        // Children before their parents: the plan lists parents first.
        for (rel, then) in planned.iter().rev() {
            self.check_cancel()?;
            let p = path.join(rel);
            match fs.stat(&p).await {
                Err(_) if !then.is_dir => self.files_done += 1,
                Err(_) => {}
                Ok(now) if !super::sync::unchanged(then, &now) => {
                    self.note_skipped(&p, CHANGED_SINCE_PREVIEW, None);
                    if !then.is_dir {
                        self.files_done += 1;
                    }
                }
                Ok(_) if then.is_dir => self.remove_dir_if_empty(fs, &p).await?,
                Ok(_) => self.remove_leaf(fs, &p).await?,
            }
        }
        self.remove_dir_if_empty(fs, path).await
    }

    /// Remove a directory, unless something is (still) in it — then it is kept
    /// and listed as skipped rather than failing the operation.
    async fn remove_dir_if_empty(&mut self, fs: &Arc<dyn Vfs>, path: &VfsPath) -> Result<()> {
        if let Err(e) = fs.remove_dir(path).await {
            if fs.read_dir(path).await.map(|c| !c.is_empty()).unwrap_or(false) {
                self.note_skipped(path, CHANGED_SINCE_PREVIEW, None);
            } else {
                self.handle_denied(&e, path, true).await?;
            }
        }
        Ok(())
    }

    /// Note that `path` was copied (see `copied`).
    fn record_copied(&mut self, path: &VfsPath, is_dir: bool) {
        if self.log_copied {
            self.copied.push((path.clone(), is_dir));
        }
    }

    /// Remove the sources copied since `copied[from]` — the second half of a
    /// move. A directory is removed only if it is empty by then: one still
    /// holding something (a file that was skipped, or that arrived during the
    /// copy) is left in place, and that is not an error.
    async fn delete_copied(&mut self, fs: &Arc<dyn Vfs>, from: usize) -> Result<()> {
        let items: Vec<(VfsPath, bool)> = self.copied.drain(from..).collect();
        for (path, is_dir) in items {
            self.check_cancel()?;
            if is_dir {
                if let Err(e) = fs.remove_dir(&path).await {
                    let still_full =
                        fs.read_dir(&path).await.map(|c| !c.is_empty()).unwrap_or(false);
                    if !still_full {
                        self.handle_denied(&e, &path, true).await?;
                    }
                }
            } else {
                self.current_name = path.file_name();
                if let Err(e) = fs.remove_file(&path).await {
                    self.handle_denied(&e, &path, false).await?;
                }
                self.emit(false);
            }
        }
        Ok(())
    }

    /// Remove one non-directory entry (a file, a link, a special file).
    async fn remove_leaf(&mut self, fs: &Arc<dyn Vfs>, path: &VfsPath) -> Result<()> {
        self.check_cancel()?;
        self.current_name = path.file_name();
        if let Err(e) = fs.remove_file(path).await {
            self.handle_denied(&e, path, false).await?;
        }
        self.files_done += 1;
        self.emit(false);
        Ok(())
    }

    /// Move one source into the freedesktop trash.
    ///
    /// Same filesystem is the normal case and is a plain rename: instant, and it
    /// preserves everything (permissions, timestamps, hard links, the lot).
    /// Across filesystems a rename is impossible, so it degrades to the ordinary
    /// copy + delete — which is exactly why this lives in the engine and not in
    /// the app layer: trashing a multi-gigabyte directory off a USB stick then
    /// still shows progress and can be cancelled.
    async fn trash_tree(&mut self, fs: &Arc<dyn Vfs>, path: VfsPath) -> Result<()> {
        self.check_cancel()?;
        self.current_name = path.file_name();
        self.emit(true);

        // Reserving writes the `.trashinfo` first, which claims the name.
        let plan = crate::trash::reserve(path.as_path())?;
        let dest = VfsPath::local(&plan.dest);

        if plan.same_device {
            // Count the subtree *before* the rename moves it out of reach, so
            // the progress totals stay honest for a one-step move.
            let mut files = 0u64;
            let mut bytes = 0u64;
            let _ = count_tree(fs, &path, &mut files, &mut bytes).await;
            // A failure here falls through to copy+delete: `same_device` is a
            // best guess and a rename can still fail across a bind mount.
            if fs.rename(&path, &dest).await.is_ok() {
                self.files_done += files.max(1);
                self.total_done += bytes;
                self.emit(true);
                return Ok(());
            }
        }

        let mark = self.copied.len();
        match self.copy_tree(fs, path.clone(), fs, dest).await {
            // Nothing was written (everything skipped): leave the source be.
            Ok(_) if self.copied.len() == mark => {
                crate::trash::rollback(&plan);
                Ok(())
            }
            // Only unlink what is safely in the trash.
            Ok(_) => self.delete_copied(fs, mark).await,
            Err(e) => {
                crate::trash::rollback(&plan);
                Err(e)
            }
        }
    }

    fn check_cancel(&self) -> Result<()> {
        if self.cancel.is_cancelled() { Err(Error::Cancelled) } else { Ok(()) }
    }

    /// Emit a progress snapshot, throttled unless `force`.
    fn emit(&mut self, force: bool) {
        let now = Instant::now();
        if !force && now.duration_since(self.last_emit) < EMIT_INTERVAL {
            return;
        }
        self.last_emit = now;
        let update = ProgressUpdate {
            id: self.id,
            verb: self.verb,
            current_name: self.current_name.clone(),
            file_done: self.file_done,
            file_total: self.file_total,
            total_done: self.total_done,
            total_total: self.total_total,
            files_done: self.files_done,
            files_total: self.files_total,
        };
        // Best-effort; if the channel is full we simply drop this frame.
        let _ = self.tx.try_send(crate::app::event::AppEvent::Progress(update));
    }
}

/// Drop a half-written destination after a cancelled or failed copy. The writer
/// is closed first (so a remote pipe releases), then the file is removed — but
/// **only when we created it**: in append mode the destination pre-existed and
/// holds the user's data, so removing it would destroy exactly what we were
/// adding to. Removal is best-effort; a leftover partial is preferable to
/// masking the original error.
async fn discard_partial(writer: BoxWrite, dst_fs: &Arc<dyn Vfs>, dst: &VfsPath, append: bool) {
    drop(writer);
    // A backend whose writer commits atomically on shutdown has written nothing
    // yet, so there is no partial destination to discard — and removing it would
    // delete the file that was already there and never got overwritten.
    if !append && !dst_fs.capabilities().atomic_write {
        let _ = dst_fs.remove_file(dst).await;
    }
}

/// Whether `dst` is `src` itself, or a path inside `src` (same backend). Used to
/// reject copying/moving a file or directory onto/into itself.
fn is_self_or_descendant(dst: &VfsPath, src: &VfsPath) -> bool {
    dst.scheme == src.scheme && dst.container == src.container && dst.path.starts_with(&src.path)
}

/// Whether copying the local `src` to `dst` would write onto `src` itself once
/// links are followed: `dst` is the same file (a symlink to it, or a hard link),
/// or — for a directory — `dst` lies inside `src`. Only plain local paths can be
/// checked; anything else is `false` (the path comparison of
/// [`is_self_or_descendant`] still applies). A symlink source is never read
/// through (it is recreated as a link), so it never lands on itself.
async fn lands_on_itself(src: &VfsPath, dst: &VfsPath) -> bool {
    if !src.is_plain_local() || !dst.is_plain_local() {
        return false;
    }
    let (src, dst) = (src.as_path(), dst.as_path());
    let Ok(s) = tokio::fs::symlink_metadata(src).await else {
        return false;
    };
    if s.file_type().is_symlink() {
        return false;
    }
    if let Ok(d) = tokio::fs::metadata(dst).await
        && same_file(src, &s, dst, &d).await
    {
        return true;
    }
    if s.is_dir()
        && let (Ok(src), Some(parent)) = (tokio::fs::canonicalize(src).await, dst.parent())
        && let Ok(parent) = tokio::fs::canonicalize(parent).await
    {
        return parent.starts_with(&src);
    }
    false
}

/// Whether two stat results are the same file.
#[cfg(unix)]
async fn same_file(
    _: &std::path::Path,
    a: &std::fs::Metadata,
    _: &std::path::Path,
    b: &std::fs::Metadata,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Whether two paths are the same file (by their resolved paths).
#[cfg(not(unix))]
async fn same_file(
    a: &std::path::Path,
    _: &std::fs::Metadata,
    b: &std::path::Path,
    _: &std::fs::Metadata,
) -> bool {
    match (tokio::fs::canonicalize(a).await, tokio::fs::canonicalize(b).await) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Count files/bytes of a (possibly already-moved) subtree. Used only to keep
/// the progress counters consistent after a fast-path rename. Errors are
/// swallowed because the source may no longer exist.
fn count_tree<'a>(
    fs: &'a Arc<dyn Vfs>,
    path: &'a VfsPath,
    files: &'a mut u64,
    bytes: &'a mut u64,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let entry = fs.stat(path).await?;
        if entry.kind == VfsKind::Dir {
            for child in fs.read_dir(path).await? {
                // A link is one item, never a tree to walk (see `delete_tree`).
                if child.kind == VfsKind::Symlink {
                    *files += 1;
                    continue;
                }
                let cp = path.join(&child.name);
                count_tree(fs, &cp, files, bytes).await?;
            }
        } else {
            *files += 1;
            *bytes += entry.size;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{OpKind, OpRequest};
    use crate::trash::test_home::TempHome;
    use crate::util::async_bridge;
    use crate::vfs::local::LocalFs;
    use std::path::PathBuf;

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir =
            std::env::temp_dir().join(format!("rc_test_{tag}_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn copies_a_directory_tree() {
        let root = unique_dir("copy");
        let src = root.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"hello world").unwrap();
        std::fs::write(src.join("sub/b.bin"), vec![7u8; 5000]).unwrap();
        let dst_dir = root.join("dest");

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        // The app would create dst_dir first; mirror that here.
        std::fs::create_dir_all(&dst_dir).unwrap();

        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        assert_eq!(std::fs::read(dst_dir.join("src/a.txt")).unwrap(), b"hello world");
        assert_eq!(std::fs::read(dst_dir.join("src/sub/b.bin")).unwrap().len(), 5000);

        std::fs::remove_dir_all(&root).ok();
    }

    /// A full mirror round trip: walk both trees, plan, and execute the plan
    /// through the engine. Exercises every step kind against a real filesystem.
    #[tokio::test]
    async fn sync_mirrors_a_tree_and_prunes_extraneous_files() {
        use crate::ops::sync::{self, SyncMode};
        let root = unique_dir("sync");
        let a = root.join("a");
        let b = root.join("b");
        // Source: a changed file, a new nested file, and an empty directory.
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(a.join("empty")).unwrap();
        std::fs::write(a.join("same.txt"), b"same").unwrap();
        std::fs::write(a.join("changed.txt"), b"NEW CONTENT").unwrap();
        std::fs::write(a.join("sub/new.bin"), vec![3u8; 4096]).unwrap();
        // Backdate the sources well beyond the mtime tolerance. This is what makes
        // the idempotency check below meaningful: freshly-written files would be
        // "unchanged" simply because everything happened within a second, hiding a
        // mirror that re-copies its whole tree on every run.
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        for f in ["same.txt", "changed.txt", "sub/new.bin"] {
            std::fs::OpenOptions::new()
                .write(true)
                .open(a.join(f))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        // Destination: one identical file, one stale, plus junk to be removed.
        std::fs::create_dir_all(b.join("junkdir")).unwrap();
        std::fs::write(b.join("same.txt"), b"same").unwrap();
        std::fs::write(b.join("changed.txt"), b"old").unwrap();
        std::fs::write(b.join("extra.txt"), b"remove me").unwrap();
        std::fs::write(b.join("junkdir/deep.txt"), b"also gone").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (pa, pb) = (VfsPath::local(&a), VfsPath::local(&b));
        let ta = sync::walk(&fs, &pa).await.unwrap();
        let tb = sync::walk(&fs, &pb).await.unwrap();
        let steps = sync::plan(&ta, &tb, [&pa, &pb], SyncMode::OneWay { delete_extraneous: true });
        assert!(!steps.is_empty(), "the trees differ, so there is work to do");

        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Sync,
            src_fs: fs.clone(),
            sources: Vec::new(),
            dst_fs: Some(fs.clone()),
            dst_dir: None,
            dst_name: None,
            overwrite_all: true, // a mirror overwrites by definition
            steps,
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(11, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        // The destination now matches the source exactly.
        assert_eq!(std::fs::read(b.join("changed.txt")).unwrap(), b"NEW CONTENT");
        assert_eq!(std::fs::read(b.join("sub/new.bin")).unwrap().len(), 4096);
        assert_eq!(std::fs::read(b.join("same.txt")).unwrap(), b"same");
        assert!(b.join("empty").is_dir(), "an empty source directory is mirrored");
        assert!(!b.join("extra.txt").exists(), "the extraneous file is gone");
        assert!(!b.join("junkdir").exists(), "the extraneous directory is gone");

        // The copies carry their source's timestamp, which is what lets the mirror
        // converge rather than re-copying everything next time.
        assert_eq!(
            std::fs::metadata(b.join("changed.txt")).unwrap().modified().unwrap(),
            old,
            "a copied file keeps the source's mtime"
        );
        // Re-planning the now-identical trees finds nothing left to do.
        let ta = sync::walk(&fs, &pa).await.unwrap();
        let tb = sync::walk(&fs, &pb).await.unwrap();
        let again = sync::plan(&ta, &tb, [&pa, &pb], SyncMode::OneWay { delete_extraneous: true });
        assert!(again.is_empty(), "a second run is a no-op: {again:?}");

        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn two_way_sync_moves_each_file_to_the_side_that_lacks_it() {
        use crate::ops::sync::{self, SyncMode};
        let root = unique_dir("sync2");
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("from_a.txt"), b"AAA").unwrap();
        std::fs::write(b.join("from_b.txt"), b"BBB").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (pa, pb) = (VfsPath::local(&a), VfsPath::local(&b));
        let ta = sync::walk(&fs, &pa).await.unwrap();
        let tb = sync::walk(&fs, &pb).await.unwrap();
        let steps = sync::plan(&ta, &tb, [&pa, &pb], SyncMode::TwoWay);

        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Sync,
            src_fs: fs.clone(),
            sources: Vec::new(),
            dst_fs: Some(fs.clone()),
            dst_dir: None,
            dst_name: None,
            overwrite_all: true,
            steps,
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(12, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        // Both sides now hold both files — copied in opposite directions by the
        // one task, and nothing was deleted.
        assert_eq!(std::fs::read(b.join("from_a.txt")).unwrap(), b"AAA");
        assert_eq!(std::fs::read(a.join("from_b.txt")).unwrap(), b"BBB");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Copy a file over an existing destination, answering the overwrite prompt
    /// with `decision`; returns the destination's resulting bytes.
    async fn copy_with_conflict(decision: OverwriteDecision) -> Vec<u8> {
        use crate::app::event::AppEvent;
        let root = unique_dir("ow");
        let src = root.join("f.txt");
        std::fs::write(&src, b"NEWDATA").unwrap();
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(dst_dir.join("f.txt"), b"OLD").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, mut rx) = async_bridge::channel();
        let (reply_tx, reply_rx) = mpsc::channel(1);
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let handle = tokio::spawn(run(7, req, tx, CancelToken::new(), reply_rx));

        // Drain progress until the conflict prompt arrives, then answer it.
        while let Some(ev) = rx.recv().await {
            if let AppEvent::Conflict(info) = ev {
                assert_eq!(info.name, "f.txt");
                assert_eq!(info.old_size, 3);
                assert_eq!(info.new_size, 7);
                reply_tx.send(TaskReply::Overwrite(decision)).await.unwrap();
                break;
            }
        }
        let _ = handle.await.unwrap();
        let bytes = std::fs::read(dst_dir.join("f.txt")).unwrap();
        std::fs::remove_dir_all(&root).ok();
        bytes
    }

    #[tokio::test]
    async fn overwrite_decision_replaces_destination() {
        assert_eq!(copy_with_conflict(OverwriteDecision::OverwriteOnce).await, b"NEWDATA");
    }

    #[tokio::test]
    async fn skip_decision_keeps_destination() {
        assert_eq!(copy_with_conflict(OverwriteDecision::SkipOnce).await, b"OLD");
    }

    #[tokio::test]
    async fn append_decision_appends_to_destination() {
        assert_eq!(copy_with_conflict(OverwriteDecision::AppendOnce).await, b"OLDNEWDATA");
    }

    #[tokio::test]
    async fn refuses_copy_and_move_onto_itself() {
        for kind in [OpKind::Copy, OpKind::Move] {
            let root = unique_dir("self");
            let file = root.join("f.txt");
            std::fs::write(&file, b"DATA").unwrap();

            let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
            let (tx, _rx) = async_bridge::channel();
            let (_reply_tx, reply_rx) = mpsc::channel(1);
            // Destination directory is the file's own directory → dst == src.
            let req = OpRequest {
                kind,
                src_fs: fs.clone(),
                sources: vec![VfsPath::local(&file)],
                dst_fs: Some(fs.clone()),
                dst_dir: Some(VfsPath::local(&root)),
                dst_name: None,
                overwrite_all: false,
                steps: Vec::new(),
            };
            let outcome = run(9, req, tx, CancelToken::new(), reply_rx).await;
            assert!(matches!(outcome, TaskOutcome::Skipped(_)), "{kind:?}: {outcome:?}");
            // The file must be untouched (not truncated, not deleted).
            assert_eq!(std::fs::read(&file).unwrap(), b"DATA", "{kind:?} left file intact");

            std::fs::remove_dir_all(&root).ok();
        }
    }

    /// The same refusal when a symlink hides that the destination is the
    /// source: a destination folder linking back to the source's folder, a
    /// destination file that is a link to (or a hard link of) the source, and
    /// a directory copied into itself through a link inside it.
    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_copy_and_move_onto_itself_through_links() {
        let run_op = |kind: OpKind, source: std::path::PathBuf, dst_dir: std::path::PathBuf| async move {
            let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
            let (tx, _rx) = async_bridge::channel();
            let (_reply_tx, reply_rx) = mpsc::channel(1);
            let req = OpRequest {
                kind,
                src_fs: fs.clone(),
                sources: vec![VfsPath::local(&source)],
                dst_fs: Some(fs.clone()),
                dst_dir: Some(VfsPath::local(&dst_dir)),
                dst_name: None,
                // No prompt to stop at: the overwrite would go straight ahead.
                overwrite_all: true,
                steps: Vec::new(),
            };
            let run = run(9, req, tx, CancelToken::new(), reply_rx);
            tokio::time::timeout(std::time::Duration::from_secs(10), run).await.expect("finishes")
        };
        // The refusal is reported, not silent.
        let reported_self = |o: &TaskOutcome| {
            matches!(o, TaskOutcome::Skipped(items)
                if items.len() == 1 && items[0].contains("the destination is the source itself"))
        };
        for kind in [OpKind::Copy, OpKind::Move] {
            let root = unique_dir("selflink");
            let file = root.join("f.txt");
            std::fs::write(&file, b"DATA").unwrap();
            // `link` is the root folder itself under another name.
            std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
            let outcome = run_op(kind, file.clone(), root.join("link")).await;
            assert!(reported_self(&outcome), "{kind:?}: {outcome:?}");
            assert_eq!(std::fs::read(&file).unwrap(), b"DATA", "{kind:?} through a dir link");

            // A destination file that is a link to the source, or a hard link.
            let other = root.join("other");
            std::fs::create_dir_all(&other).unwrap();
            std::os::unix::fs::symlink(&file, other.join("f.txt")).unwrap();
            let outcome = run_op(kind, file.clone(), other.clone()).await;
            assert!(reported_self(&outcome), "{kind:?}: {outcome:?}");
            assert_eq!(std::fs::read(&file).unwrap(), b"DATA", "{kind:?} onto a file link");
            let hard = root.join("hard");
            std::fs::create_dir_all(&hard).unwrap();
            std::fs::hard_link(&file, hard.join("f.txt")).unwrap();
            let outcome = run_op(kind, file.clone(), hard.clone()).await;
            assert!(reported_self(&outcome), "{kind:?}: {outcome:?}");
            assert_eq!(std::fs::read(&file).unwrap(), b"DATA", "{kind:?} onto a hard link");

            // A directory copied into itself through a link inside it.
            let dir = root.join("d");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("inner.txt"), b"x").unwrap();
            std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();
            let outcome = run_op(kind, dir.clone(), dir.join("loop")).await;
            assert!(reported_self(&outcome), "{kind:?}: {outcome:?}");
            assert_eq!(std::fs::read(dir.join("inner.txt")).unwrap(), b"x", "{kind:?} dir");
            assert!(!dir.join("d").exists(), "{kind:?}: nothing was copied into itself");

            std::fs::remove_dir_all(&root).ok();
        }
    }

    /// What the destination cannot hold is reported at the end, and a pipe is
    /// never opened (which would hang the copy): a symlink copied to a backend
    /// without links, and a FIFO, both show up in the outcome — and a move keeps
    /// both sources.
    #[cfg(unix)]
    #[tokio::test]
    async fn links_and_pipes_that_cannot_be_copied_are_reported() {
        let root = unique_dir("skipreport");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("plain.txt"), b"x").unwrap();
        nix::unistd::mkfifo(&src.join("pipe"), nix::sys::stat::Mode::from_bits_truncate(0o644))
            .unwrap();
        std::os::unix::fs::symlink("plain.txt", src.join("link")).unwrap();
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&dst_dir).unwrap();

        /// A local destination that cannot create symlinks (like FTP or a zip).
        struct NoLinks(LocalFs);
        #[async_trait::async_trait]
        impl Vfs for NoLinks {
            fn scheme(&self) -> &str {
                self.0.scheme()
            }
            fn capabilities(&self) -> crate::vfs::Capabilities {
                self.0.capabilities()
            }
            async fn read_dir(&self, p: &VfsPath) -> Result<Vec<crate::vfs::VfsEntry>> {
                self.0.read_dir(p).await
            }
            async fn stat(&self, p: &VfsPath) -> Result<crate::vfs::VfsEntry> {
                self.0.stat(p).await
            }
            async fn open_read(&self, p: &VfsPath) -> Result<crate::vfs::BoxRead> {
                self.0.open_read(p).await
            }
            async fn open_write(
                &self,
                p: &VfsPath,
                m: crate::vfs::WriteMeta,
            ) -> Result<crate::vfs::BoxWrite> {
                self.0.open_write(p, m).await
            }
            async fn mkdir(&self, p: &VfsPath) -> Result<()> {
                self.0.mkdir(p).await
            }
            async fn remove_file(&self, p: &VfsPath) -> Result<()> {
                self.0.remove_file(p).await
            }
            async fn remove_dir(&self, p: &VfsPath) -> Result<()> {
                self.0.remove_dir(p).await
            }
            async fn rename(&self, a: &VfsPath, b: &VfsPath) -> Result<()> {
                self.0.rename(a, b).await
            }
        }

        let src_fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let dst_fs: Arc<dyn Vfs> = Arc::new(NoLinks(LocalFs::new()));
        let (tx, _rx) = async_bridge::channel();
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let req = OpRequest {
            kind: OpKind::Move,
            src_fs,
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(dst_fs),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let run = run(3, req, tx, CancelToken::new(), reply_rx);
        let outcome =
            tokio::time::timeout(std::time::Duration::from_secs(10), run).await.expect("no hang");
        let TaskOutcome::Skipped(items) = &outcome else { panic!("{outcome:?}") };
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(items.iter().any(|i| i.contains("/link") && i.contains("symbolic link")));
        assert!(items.iter().any(|i| i.contains("/pipe") && i.contains("special file")));
        // The regular file moved; what could not be copied stayed behind.
        assert_eq!(std::fs::read(dst_dir.join("src/plain.txt")).unwrap(), b"x");
        assert!(!dst_dir.join("src/pipe").exists());
        assert!(src.join("pipe").exists() && src.join("link").symlink_metadata().is_ok());

        std::fs::remove_dir_all(&root).ok();
    }

    /// Deleting a folder that holds a link to another folder removes the link
    /// and nothing it points to — even on a backend whose stat follows links
    /// (as SFTP's once did) and so calls the link a directory. A link cycle
    /// does not send the walk round in circles either.
    #[cfg(unix)]
    #[tokio::test]
    async fn delete_never_walks_into_a_linked_directory() {
        /// Local files, but `stat` follows a final symlink.
        struct FollowLinks(LocalFs);
        #[async_trait::async_trait]
        impl Vfs for FollowLinks {
            fn scheme(&self) -> &str {
                self.0.scheme()
            }
            fn capabilities(&self) -> crate::vfs::Capabilities {
                self.0.capabilities()
            }
            async fn read_dir(&self, p: &VfsPath) -> Result<Vec<crate::vfs::VfsEntry>> {
                self.0.read_dir(p).await
            }
            async fn stat(&self, p: &VfsPath) -> Result<crate::vfs::VfsEntry> {
                let mut e = self.0.stat(p).await?;
                if e.kind == VfsKind::Symlink
                    && let Ok(m) = tokio::fs::metadata(p.as_path()).await
                {
                    e.kind = if m.is_dir() { VfsKind::Dir } else { VfsKind::File };
                }
                Ok(e)
            }
            async fn open_read(&self, p: &VfsPath) -> Result<crate::vfs::BoxRead> {
                self.0.open_read(p).await
            }
            async fn open_write(
                &self,
                p: &VfsPath,
                m: crate::vfs::WriteMeta,
            ) -> Result<crate::vfs::BoxWrite> {
                self.0.open_write(p, m).await
            }
            async fn mkdir(&self, p: &VfsPath) -> Result<()> {
                self.0.mkdir(p).await
            }
            async fn remove_file(&self, p: &VfsPath) -> Result<()> {
                self.0.remove_file(p).await
            }
            async fn remove_dir(&self, p: &VfsPath) -> Result<()> {
                self.0.remove_dir(p).await
            }
            async fn rename(&self, a: &VfsPath, b: &VfsPath) -> Result<()> {
                self.0.rename(a, b).await
            }
        }

        let root = unique_dir("linkdelete");
        let keep = root.join("keep");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(keep.join("precious.txt"), b"keep me").unwrap();
        let doomed = root.join("doomed");
        std::fs::create_dir_all(&doomed).unwrap();
        std::fs::write(doomed.join("junk.txt"), b"junk").unwrap();
        std::os::unix::fs::symlink(&keep, doomed.join("to_keep")).unwrap();
        std::os::unix::fs::symlink("..", doomed.join("loop")).unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(FollowLinks(LocalFs::new()));
        let (tx, _rx) = async_bridge::channel();
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let req = OpRequest {
            kind: OpKind::Delete,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&doomed)],
            dst_fs: None,
            dst_dir: None,
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let run = run(4, req, tx, CancelToken::new(), reply_rx);
        let outcome =
            tokio::time::timeout(std::time::Duration::from_secs(10), run).await.expect("no loop");
        assert!(matches!(outcome, TaskOutcome::Done), "{outcome:?}");
        assert!(!doomed.exists(), "the folder and its links are gone");
        assert_eq!(std::fs::read(keep.join("precious.txt")).unwrap(), b"keep me");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Abort reaches a transfer that is waiting on a question nobody answers
    /// (one that was never shown, say): it stops instead of waiting for good.
    #[tokio::test]
    async fn abort_stops_a_transfer_waiting_on_an_unanswered_question() {
        let root = unique_dir("unanswered");
        std::fs::write(root.join("a.txt"), b"new").unwrap();
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(dst_dir.join("a.txt"), b"old").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, mut rx) = async_bridge::channel();
        // Keep the reply sender alive but never answer.
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(root.join("a.txt"))],
            dst_fs: Some(fs),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let cancel = CancelToken::new();
        let task = tokio::spawn(run(6, req, tx, cancel.clone(), reply_rx));
        // Wait for the question, then abort without answering it.
        loop {
            match rx.recv().await {
                Some(crate::app::event::AppEvent::Conflict(_)) => break,
                Some(_) => continue,
                None => panic!("no question asked"),
            }
        }
        cancel.cancel();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("Abort is heard while waiting")
            .unwrap();
        assert!(matches!(outcome, TaskOutcome::Cancelled), "{outcome:?}");
        assert_eq!(std::fs::read(dst_dir.join("a.txt")).unwrap(), b"old");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A move that has to copy (across backends) removes exactly what it
    /// copied: a file that appears in the source folder while the copy runs,
    /// and one that could not be copied (a pipe here), both stay — and so does
    /// the folder holding them.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_deletes_only_what_it_copied() {
        /// Local files; reading `a.txt` makes `late.txt` appear beside it, as if
        /// someone saved it there mid-copy.
        struct Busy(LocalFs);
        #[async_trait::async_trait]
        impl Vfs for Busy {
            fn scheme(&self) -> &str {
                self.0.scheme()
            }
            fn capabilities(&self) -> crate::vfs::Capabilities {
                self.0.capabilities()
            }
            async fn read_dir(&self, p: &VfsPath) -> Result<Vec<crate::vfs::VfsEntry>> {
                self.0.read_dir(p).await
            }
            async fn stat(&self, p: &VfsPath) -> Result<crate::vfs::VfsEntry> {
                self.0.stat(p).await
            }
            async fn open_read(&self, p: &VfsPath) -> Result<crate::vfs::BoxRead> {
                if p.file_name() == "a.txt" {
                    let late = p.as_path().with_file_name("late.txt");
                    std::fs::write(late, b"new arrival").unwrap();
                }
                self.0.open_read(p).await
            }
            async fn open_write(
                &self,
                p: &VfsPath,
                m: crate::vfs::WriteMeta,
            ) -> Result<crate::vfs::BoxWrite> {
                self.0.open_write(p, m).await
            }
            async fn mkdir(&self, p: &VfsPath) -> Result<()> {
                self.0.mkdir(p).await
            }
            async fn remove_file(&self, p: &VfsPath) -> Result<()> {
                self.0.remove_file(p).await
            }
            async fn remove_dir(&self, p: &VfsPath) -> Result<()> {
                self.0.remove_dir(p).await
            }
            async fn rename(&self, a: &VfsPath, b: &VfsPath) -> Result<()> {
                self.0.rename(a, b).await
            }
        }

        let root = unique_dir("movecopied");
        let src = root.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"b").unwrap();
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&dst_dir).unwrap();

        let move_it = |src: std::path::PathBuf, dst_dir: std::path::PathBuf| async move {
            let src_fs: Arc<dyn Vfs> = Arc::new(Busy(LocalFs::new()));
            let dst_fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
            let (tx, _rx) = async_bridge::channel();
            let (_reply_tx, reply_rx) = mpsc::channel(1);
            let req = OpRequest {
                kind: OpKind::Move,
                src_fs,
                sources: vec![VfsPath::local(&src)],
                dst_fs: Some(dst_fs),
                dst_dir: Some(VfsPath::local(&dst_dir)),
                dst_name: None,
                overwrite_all: false,
                steps: Vec::new(),
            };
            run(8, req, tx, CancelToken::new(), reply_rx).await
        };

        let outcome = move_it(src.clone(), dst_dir.clone()).await;
        assert!(matches!(outcome, TaskOutcome::Done), "{outcome:?}");
        // What was copied moved...
        assert_eq!(std::fs::read(dst_dir.join("src/a.txt")).unwrap(), b"a");
        assert_eq!(std::fs::read(dst_dir.join("src/sub/b.txt")).unwrap(), b"b");
        assert!(!src.join("a.txt").exists() && !src.join("sub").exists());
        // ...and the late arrival was not deleted with it.
        assert_eq!(std::fs::read(src.join("late.txt")).unwrap(), b"new arrival");

        // A partly copied folder: the copied file goes, the pipe and its
        // folder stay.
        let src2 = root.join("src2");
        std::fs::create_dir_all(&src2).unwrap();
        std::fs::write(src2.join("c.txt"), b"c").unwrap();
        nix::unistd::mkfifo(&src2.join("pipe"), nix::sys::stat::Mode::from_bits_truncate(0o644))
            .unwrap();
        let outcome = move_it(src2.clone(), dst_dir.clone()).await;
        assert!(matches!(outcome, TaskOutcome::Skipped(_)), "{outcome:?}");
        assert_eq!(std::fs::read(dst_dir.join("src2/c.txt")).unwrap(), b"c");
        assert!(!src2.join("c.txt").exists(), "the copied file was removed");
        assert!(src2.join("pipe").exists(), "what was not copied stays");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Changes made after the preview are not overwritten or deleted: the
    /// preview can sit open a while, and the user agreed to what it showed.
    #[tokio::test]
    async fn sync_leaves_alone_what_changed_after_the_preview() {
        use crate::ops::sync::{self, SyncMode};
        let root = unique_dir("syncstale");
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::write(a.join("changed.txt"), b"NEW").unwrap();
        std::fs::write(a.join("sub/new.txt"), b"from a").unwrap();
        std::fs::write(a.join("plain.txt"), b"copy me").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        for f in ["changed.txt", "sub/new.txt", "plain.txt"] {
            std::fs::File::options()
                .write(true)
                .open(a.join(f))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        std::fs::create_dir_all(b.join("junkdir")).unwrap();
        std::fs::write(b.join("changed.txt"), b"old").unwrap();
        std::fs::write(b.join("extra.txt"), b"remove me").unwrap();
        std::fs::write(b.join("junkdir/deep.txt"), b"also gone").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (pa, pb) = (VfsPath::local(&a), VfsPath::local(&b));
        let ta = sync::walk(&fs, &pa).await.unwrap();
        let tb = sync::walk(&fs, &pb).await.unwrap();
        let steps = sync::plan(&ta, &tb, [&pa, &pb], SyncMode::OneWay { delete_extraneous: true });

        // Meanwhile, on the destination: a file to be overwritten is edited, a
        // file to be created appears, a file to be deleted is edited, and a new
        // file lands in a directory that is to be deleted.
        std::fs::write(b.join("changed.txt"), b"edited after the preview").unwrap();
        std::fs::create_dir_all(b.join("sub")).unwrap();
        std::fs::write(b.join("sub/new.txt"), b"made after the preview").unwrap();
        std::fs::write(b.join("extra.txt"), b"edited, keep me").unwrap();
        std::fs::write(b.join("junkdir/late.txt"), b"arrived after the preview").unwrap();

        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Sync,
            src_fs: fs.clone(),
            sources: Vec::new(),
            dst_fs: Some(fs.clone()),
            dst_dir: None,
            dst_name: None,
            overwrite_all: true,
            steps,
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(12, req, tx, CancelToken::new(), reply_rx).await;
        let TaskOutcome::Skipped(items) = &outcome else { panic!("{outcome:?}") };
        assert!(items.iter().all(|i| i.contains("changed since the preview")), "{items:?}");
        assert_eq!(items.len(), 4, "{items:?}");

        assert_eq!(std::fs::read(b.join("changed.txt")).unwrap(), b"edited after the preview");
        assert_eq!(std::fs::read(b.join("sub/new.txt")).unwrap(), b"made after the preview");
        assert_eq!(std::fs::read(b.join("extra.txt")).unwrap(), b"edited, keep me");
        assert_eq!(
            std::fs::read(b.join("junkdir/late.txt")).unwrap(),
            b"arrived after the preview"
        );
        // What did not change was still carried out.
        assert!(!b.join("junkdir/deep.txt").exists(), "the planned delete inside went ahead");
        assert_eq!(std::fs::read(b.join("plain.txt")).unwrap(), b"copy me");
        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn refuses_copy_dir_into_itself() {
        let root = unique_dir("selfdir");
        let dir = root.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("inner.txt"), b"x").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        // Copy d into d → dst d/d would be a descendant of the source.
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&dir)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let outcome = run(10, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Skipped(_)), "{outcome:?}");
        assert!(!dir.join("d").exists(), "must not recurse into itself");

        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn deletes_a_directory_tree() {
        let root = unique_dir("del");
        let victim = root.join("victim");
        std::fs::create_dir_all(victim.join("inner")).unwrap();
        std::fs::write(victim.join("inner/x"), b"x").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Delete,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&victim)],
            dst_fs: None,
            dst_dir: None,
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(2, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done));
        assert!(!victim.exists());

        std::fs::remove_dir_all(&root).ok();
    }

    /// A plain copy carries the source's timestamp across, like `cp -p`, so a
    /// copied file keeps its date instead of being stamped "now".
    #[tokio::test]
    async fn copy_preserves_source_mtime() {
        let root = unique_dir("copy_mtime");
        let src = root.join("a.txt");
        std::fs::write(&src, b"dated").unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        std::fs::File::options().write(true).open(&src).unwrap().set_modified(old).unwrap();
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        let got = std::fs::metadata(dst_dir.join("a.txt")).unwrap().modified().unwrap();
        assert_eq!(got, old, "the copy kept the source's mtime");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Trashing on the same filesystem is a rename into the trash's `files/`,
    /// with a matching `.trashinfo` recording where it came from.
    #[tokio::test]
    async fn trash_moves_the_file_and_writes_its_info_sidecar() {
        // Point the trash at a temp HOME so the real ~/.local/share/Trash is
        // never touched, and the source shares its filesystem (so it renames).
        let root = unique_dir("trash_op");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _guard = TempHome::set(&home);

        let src = root.join("doomed.txt");
        std::fs::write(&src, b"bye").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Trash,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: None,
            dst_dir: None,
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        assert!(!src.exists(), "the original is gone from the panel's directory");
        let trash = home.join(".local/share/Trash");
        let dest = trash.join("files/doomed.txt");
        assert!(dest.is_file(), "it is in the trash");
        assert_eq!(std::fs::read(&dest).unwrap(), b"bye", "contents intact");

        let info = std::fs::read_to_string(trash.join("info/doomed.txt.trashinfo")).unwrap();
        assert!(info.starts_with("[Trash Info]\n"), "{info}");
        assert!(info.contains(&format!("Path={}", src.display())), "records the origin: {info}");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Escalation is only offered where it could actually work. `sudo` has no
    /// bearing on what an SFTP server or a `.zip` will allow, so offering it
    /// there would be a lie.
    #[test]
    fn only_plain_local_paths_are_escalatable() {
        let local = VfsPath::local("/etc/hosts");
        let remote =
            VfsPath { scheme: "sftp-0".into(), path: "/etc/hosts".into(), container: None };
        let in_archive = VfsPath {
            scheme: "archive".into(),
            path: "/inside.txt".into(),
            container: Some("/home/u/a.zip".into()),
        };

        assert_eq!(Engine::escalatable(&[&local]), cfg!(unix));
        assert!(!Engine::escalatable(&[&remote]));
        assert!(!Engine::escalatable(&[&in_archive]));
        // A mixed copy (local -> remote) is not escalatable either: the half
        // that failed may well be the remote one.
        assert!(!Engine::escalatable(&[&local, &remote]));
    }

    /// A copy that hits an unreadable file must pause and ask, not die — and
    /// answering "Skip" must let the rest of the operation finish. Before this,
    /// the first `EACCES` failed the whole run and left everything after it
    /// uncopied.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_denied_file_asks_and_skip_lets_the_rest_finish() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::Uid::effective().is_root() {
            eprintln!("skipping: root can read anything");
            return;
        }
        let root = unique_dir("denied_skip");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        // Three files, the middle one unreadable.
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        std::fs::write(src.join("b.txt"), b"b").unwrap();
        std::fs::write(src.join("c.txt"), b"c").unwrap();
        std::fs::set_permissions(src.join("b.txt"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, mut rx) = async_bridge::channel();
        let (reply_tx, reply_rx) = mpsc::channel(4);
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };

        // Answer every denial with Skip, as the UI would.
        let answerer = tokio::spawn(async move {
            let mut asked = 0;
            while let Some(ev) = rx.recv().await {
                if let crate::app::event::AppEvent::PermissionDenied(info) = ev {
                    asked += 1;
                    assert!(info.escalatable, "a local file is escalatable");
                    assert!(
                        info.path.contains("b.txt"),
                        "asked about the right file: {}",
                        info.path
                    );
                    let _ = reply_tx.send(TaskReply::Privilege(PrivDecision::Skip)).await;
                }
            }
            asked
        });

        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "the op completes: {outcome:?}");
        let asked = answerer.await.unwrap();
        assert_eq!(asked, 1, "asked exactly once, about the one denied file");

        // The readable files either side of it made it across.
        assert_eq!(std::fs::read(dst_dir.join("src/a.txt")).unwrap(), b"a");
        assert_eq!(std::fs::read(dst_dir.join("src/c.txt")).unwrap(), b"c");
        assert!(!dst_dir.join("src/b.txt").exists(), "the skipped file was not created");

        let _ = std::fs::set_permissions(src.join("b.txt"), std::fs::Permissions::from_mode(0o644));
        std::fs::remove_dir_all(&root).ok();
    }

    /// A move whose copy is refused on permissions and answered with Skip must
    /// keep its source: nothing was written anywhere, so deleting it would lose
    /// the file outright. Covers a lone file and a directory whose destination
    /// cannot even be created.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_move_skipped_on_a_denial_keeps_its_source() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::Uid::effective().is_root() {
            return;
        }
        let root = unique_dir("denied_move");
        std::fs::create_dir_all(root.join("tree/sub")).unwrap();
        std::fs::write(root.join("lone.txt"), b"precious").unwrap();
        std::fs::write(root.join("tree/sub/deep.txt"), b"deep").unwrap();
        // A destination nobody may write into.
        let dst_dir = root.join("locked");
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::set_permissions(&dst_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        for name in ["lone.txt", "tree"] {
            let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
            let (tx, mut rx) = async_bridge::channel();
            let (reply_tx, reply_rx) = mpsc::channel(4);
            let req = OpRequest {
                kind: OpKind::Move,
                src_fs: fs.clone(),
                sources: vec![VfsPath::local(root.join(name))],
                dst_fs: Some(fs.clone()),
                dst_dir: Some(VfsPath::local(&dst_dir)),
                dst_name: None,
                overwrite_all: false,
                steps: Vec::new(),
            };
            let answerer = tokio::spawn(async move {
                let mut asked = 0;
                while let Some(ev) = rx.recv().await {
                    if let crate::app::event::AppEvent::PermissionDenied(_) = ev {
                        asked += 1;
                        let _ = reply_tx.send(TaskReply::Privilege(PrivDecision::Skip)).await;
                    }
                }
                asked
            });
            let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
            assert!(matches!(outcome, TaskOutcome::Done), "{name}: {outcome:?}");
            assert_eq!(answerer.await.unwrap(), 1, "{name}: asked once");
        }
        assert_eq!(std::fs::read(root.join("lone.txt")).unwrap(), b"precious");
        assert_eq!(std::fs::read(root.join("tree/sub/deep.txt")).unwrap(), b"deep");

        let _ = std::fs::set_permissions(&dst_dir, std::fs::Permissions::from_mode(0o755));
        std::fs::remove_dir_all(&root).ok();
    }

    /// "Skip all" answers once for a whole tree of denials.
    #[cfg(unix)]
    #[tokio::test]
    async fn skip_all_answers_once_for_every_later_denial() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::Uid::effective().is_root() {
            return;
        }
        let root = unique_dir("denied_skipall");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for n in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(src.join(n), b"x").unwrap();
            std::fs::set_permissions(src.join(n), std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, mut rx) = async_bridge::channel();
        let (reply_tx, reply_rx) = mpsc::channel(4);
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let answerer = tokio::spawn(async move {
            let mut asked = 0;
            while let Some(ev) = rx.recv().await {
                if matches!(ev, crate::app::event::AppEvent::PermissionDenied(_)) {
                    asked += 1;
                    let _ = reply_tx.send(TaskReply::Privilege(PrivDecision::SkipAll)).await;
                }
            }
            asked
        });

        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "{outcome:?}");
        assert_eq!(answerer.await.unwrap(), 1, "three denials, one question");

        for n in ["a.txt", "b.txt", "c.txt"] {
            let _ = std::fs::set_permissions(src.join(n), std::fs::Permissions::from_mode(0o644));
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// Answering "Abort" stops the operation rather than skipping on.
    #[cfg(unix)]
    #[tokio::test]
    async fn abort_at_a_denial_stops_the_operation() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::Uid::effective().is_root() {
            return;
        }
        let root = unique_dir("denied_abort");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        std::fs::set_permissions(src.join("a.txt"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, mut rx) = async_bridge::channel();
        let (reply_tx, reply_rx) = mpsc::channel(4);
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if matches!(ev, crate::app::event::AppEvent::PermissionDenied(_)) {
                    let _ = reply_tx.send(TaskReply::Privilege(PrivDecision::Abort)).await;
                }
            }
        });

        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Cancelled), "abort cancels: {outcome:?}");

        let _ = std::fs::set_permissions(src.join("a.txt"), std::fs::Permissions::from_mode(0o644));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Interop: what we write must be readable by the tools people actually
    /// restore with. Runs `trash-list` (trash-cli) against a sandboxed
    /// `XDG_DATA_HOME` and checks it reports our entry and its original path.
    /// Skipped where trash-cli isn't installed, so CI stays green without it.
    #[tokio::test]
    async fn a_trashed_file_is_readable_by_trash_cli() {
        let Ok(tool) = which_trash_list() else {
            eprintln!("skipping: trash-list (trash-cli) not installed");
            return;
        };
        let root = unique_dir("trash_interop");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _guard = TempHome::set(&home);

        let src = root.join("interop probe.txt");
        std::fs::write(&src, b"x").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Trash,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: None,
            dst_dir: None,
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        let out = std::process::Command::new(tool)
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .output()
            .expect("run trash-list");
        let listing = String::from_utf8_lossy(&out.stdout);
        assert!(
            listing.contains("interop probe.txt"),
            "trash-cli should list what we trashed (note the space in the name); got: {listing}"
        );
        assert!(
            listing.contains(&src.display().to_string()),
            "and should decode the original path back: {listing}"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// `trash-list` on PATH, if it is installed.
    fn which_trash_list() -> std::result::Result<PathBuf, ()> {
        let path = std::env::var_os("PATH").ok_or(())?;
        std::env::split_paths(&path)
            .map(|dir| dir.join("trash-list"))
            .find(|p| p.is_file())
            .ok_or(())
    }

    /// A whole directory goes in one piece, contents and all.
    #[tokio::test]
    async fn trash_takes_a_directory_tree_whole() {
        let root = unique_dir("trash_tree");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _guard = TempHome::set(&home);

        let src = root.join("project");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"a").unwrap();
        std::fs::write(src.join("sub/b.txt"), b"b").unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Trash,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: None,
            dst_dir: None,
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        assert!(!src.exists());
        let files = home.join(".local/share/Trash/files");
        assert_eq!(std::fs::read(files.join("project/sub/b.txt")).unwrap(), b"b");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Trashing two files of the same name must not lose one: the second gets a
    /// numbered name and its own sidecar.
    #[tokio::test]
    async fn trashing_the_same_name_twice_keeps_both() {
        let root = unique_dir("trash_dup");
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _guard = TempHome::set(&home);

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        for body in [b"first".as_slice(), b"second".as_slice()] {
            let src = root.join("same.txt");
            std::fs::write(&src, body).unwrap();
            let (tx, _rx) = async_bridge::channel();
            let req = OpRequest {
                kind: OpKind::Trash,
                src_fs: fs.clone(),
                sources: vec![VfsPath::local(&src)],
                dst_fs: None,
                dst_dir: None,
                dst_name: None,
                overwrite_all: false,
                steps: Vec::new(),
            };
            let (_reply_tx, reply_rx) = mpsc::channel(1);
            let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
            assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");
        }

        let files = home.join(".local/share/Trash/files");
        assert_eq!(std::fs::read(files.join("same.txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(files.join("same (2).txt")).unwrap(), b"second");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Regression test for the ordering bug: the timestamp must be stamped
    /// *before* the destination is chmod'ed read-only, and via a call that does
    /// not need a write-open. Both the mode and the mtime have to survive.
    #[cfg(unix)]
    #[tokio::test]
    async fn copy_preserves_mtime_on_a_readonly_source() {
        use std::os::unix::fs::PermissionsExt;
        let root = unique_dir("copy_ro_mtime");
        let src = root.join("ro.txt");
        std::fs::write(&src, b"read only").unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        std::fs::File::options().write(true).open(&src).unwrap().set_modified(old).unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o444)).unwrap();
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();

        let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs: fs.clone(),
            sources: vec![VfsPath::local(&src)],
            dst_fs: Some(fs.clone()),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Done), "outcome: {outcome:?}");

        let meta = std::fs::metadata(dst_dir.join("ro.txt")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o444, "mode carried over");
        assert_eq!(meta.modified().unwrap(), old, "mtime survived the read-only mode");
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod partial_cleanup_tests {
    use super::*;
    use crate::ops::{OpKind, OpRequest};
    use crate::util::async_bridge;
    use crate::vfs::local::LocalFs;
    use crate::vfs::testmock::MockVfs;

    fn unique_dir(tag: &str) -> std::path::PathBuf {
        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir =
            std::env::temp_dir().join(format!("rc_test_{tag}_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A source read that drops mid-copy must not leave a truncated file at the
    /// destination — the read-error path now cleans up like cancel/write errors.
    #[tokio::test]
    async fn copy_removes_the_partial_destination_on_a_read_error() {
        let root = unique_dir("readerr");
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();

        // A mock source claiming 100 bytes but failing after 10.
        let src_fs: Arc<dyn Vfs> =
            MockVfs { file_size: 100, read_fail_after: Some(10), ..Default::default() }.arc();
        let dst_fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs,
            sources: vec![VfsPath {
                scheme: "mock".into(),
                path: "/src.bin".into(),
                container: None,
            }],
            dst_fs: Some(dst_fs),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            overwrite_all: false,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(
            matches!(outcome, TaskOutcome::Failed(_)),
            "the read error fails the op: {outcome:?}"
        );
        assert!(
            !dst_dir.join("src.bin").exists(),
            "the truncated destination file was removed, not left behind"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// An overwrite whose copy fails partway leaves the old destination file
    /// as it was (and no temporary file behind) instead of losing it.
    #[tokio::test]
    async fn a_failed_overwrite_keeps_the_old_file() {
        let root = unique_dir("overwrite_fail");
        let dst_dir = root.join("dest");
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(dst_dir.join("src.bin"), b"the old contents").unwrap();

        let src_fs: Arc<dyn Vfs> =
            MockVfs { file_size: 100, read_fail_after: Some(10), ..Default::default() }.arc();
        let dst_fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
        let (tx, _rx) = async_bridge::channel();
        let req = OpRequest {
            kind: OpKind::Copy,
            src_fs,
            sources: vec![VfsPath {
                scheme: "mock".into(),
                path: "/src.bin".into(),
                container: None,
            }],
            dst_fs: Some(dst_fs),
            dst_dir: Some(VfsPath::local(&dst_dir)),
            dst_name: None,
            // Overwrite without asking.
            overwrite_all: true,
            steps: Vec::new(),
        };
        let (_reply_tx, reply_rx) = mpsc::channel(1);
        let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
        assert!(matches!(outcome, TaskOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(std::fs::read(dst_dir.join("src.bin")).unwrap(), b"the old contents");
        let left: Vec<_> = std::fs::read_dir(&dst_dir).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "no temporary file left behind: {left:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Overwriting a destination that is a symlink replaces the link with the
    /// file, leaving the file it pointed to alone — for a copy and a move.
    #[cfg(unix)]
    #[tokio::test]
    async fn overwriting_a_symlink_replaces_the_link_not_its_target() {
        for kind in [OpKind::Copy, OpKind::Move] {
            let root = unique_dir("overwrite_link");
            std::fs::write(root.join("new.txt"), b"new").unwrap();
            std::fs::write(root.join("elsewhere.txt"), b"untouched").unwrap();
            let dst_dir = root.join("dest");
            std::fs::create_dir_all(&dst_dir).unwrap();
            std::os::unix::fs::symlink(root.join("elsewhere.txt"), dst_dir.join("new.txt"))
                .unwrap();

            let fs: Arc<dyn Vfs> = Arc::new(LocalFs::new());
            let (tx, _rx) = async_bridge::channel();
            let req = OpRequest {
                kind,
                src_fs: fs.clone(),
                sources: vec![VfsPath::local(root.join("new.txt"))],
                dst_fs: Some(fs),
                dst_dir: Some(VfsPath::local(&dst_dir)),
                dst_name: None,
                overwrite_all: true,
                steps: Vec::new(),
            };
            let (_reply_tx, reply_rx) = mpsc::channel(1);
            let outcome = run(1, req, tx, CancelToken::new(), reply_rx).await;
            assert!(matches!(outcome, TaskOutcome::Done), "{kind:?}: {outcome:?}");
            let placed = dst_dir.join("new.txt");
            assert!(!placed.symlink_metadata().unwrap().file_type().is_symlink(), "{kind:?}");
            assert_eq!(std::fs::read(&placed).unwrap(), b"new", "{kind:?}");
            assert_eq!(std::fs::read(root.join("elsewhere.txt")).unwrap(), b"untouched");
            let left: Vec<_> = std::fs::read_dir(&dst_dir).unwrap().flatten().collect();
            assert_eq!(left.len(), 1, "{kind:?}: no temporary file left: {left:?}");
            std::fs::remove_dir_all(&root).ok();
        }
    }
}
