//! File operations: transfers, deletes, multi-rename, and archive ops.

use super::*;

impl AppState {
    pub(in crate::app::state) async fn begin_transfer(
        &mut self,
        kind: OpKind,
        sources: Vec<VfsPath>,
        dest: &str,
    ) {
        // The destination defaults to the *other* panel's backend, but a typed
        // `scheme://` prefix (or its absence on a remote panel) can redirect it
        // to any registered backend — letting a local path override a remote one.
        let other = self.other_index();
        let target = dest_vfspath(dest, &self.panels[other].cwd, &self.panels[self.active].cwd);
        let ends_with_sep = dest.ends_with('/') || dest.ends_with(std::path::MAIN_SEPARATOR);
        self.begin_transfer_to(kind, sources, target, ends_with_sep).await;
    }

    /// Shift-F6 with nothing marked: rename the file under the cursor where it
    /// is (MC's rename mode). The prompt holds just its name, and whatever is
    /// typed is taken relative to the file's own directory — not, as with F6,
    /// the other panel's.
    pub(in crate::app::state) fn open_rename_in_place(&mut self) {
        let p = &self.panels[self.active];
        let Some(source) = p.operation_targets().into_iter().next() else { return };
        if !p.backend.capabilities().writable {
            self.show_error(crate::l10n::tr("That panel's filesystem is read-only"));
            return;
        }
        let name = source.file_name();
        self.dialog = Some(Dialog::Input(InputDialog::new(
            "Rename",
            "Rename to:",
            name,
            InputPurpose::RenameDest(source),
        )));
    }

    /// Submit of [`open_rename_in_place`](Self::open_rename_in_place). A typed
    /// `scheme://` target still goes anywhere, as it would from F6.
    pub(in crate::app::state) async fn begin_rename(&mut self, source: VfsPath, dest: &str) {
        if split_scheme(dest).is_some() {
            return self.begin_transfer(OpKind::Move, vec![source], dest).await;
        }
        let Some(dir) = source.parent() else { return };
        let target = resolve_dest_on(dest, &dir);
        let ends_with_sep = dest.ends_with('/') || dest.ends_with(std::path::MAIN_SEPARATOR);
        self.begin_transfer_to(OpKind::Move, vec![source], target, ends_with_sep).await;
    }

    /// Copy or move `sources` to an already-resolved `target` (see
    /// [`begin_transfer`](Self::begin_transfer)). `ends_with_sep`: the target
    /// was typed with a trailing separator, so it names a directory.
    async fn begin_transfer_to(
        &mut self,
        kind: OpKind,
        sources: Vec<VfsPath>,
        target: VfsPath,
        ends_with_sep: bool,
    ) {
        let active = self.active;
        // Into a native archive from ordinary local files → rebuild the archive
        // once with all of them, which is far cheaper than the generic engine's
        // rebuild-per-file. Anything else (sources inside another archive, an
        // extfs mount or a remote host) has no local path to read, so it takes
        // the generic path below and streams through `open_read`/`open_write`
        // like any other backend pair.
        if target.is_native_archive() && sources.iter().all(|s| s.is_plain_local()) {
            self.begin_archive_add(ArchiveAdd { kind, sources, dest: target });
            return;
        }
        let dst_fs = match self.registry.resolve(&target) {
            Ok(b) => b,
            Err(e) => {
                self.show_error(format!("Cannot resolve destination: {e}"));
                return;
            }
        };

        // mc-style disambiguation: a single source whose typed target is neither an
        // existing directory nor slash-terminated is a rename/move-to-name — the
        // last component is the new name and `target`'s parent is the container.
        // Otherwise the target *is* the directory the sources drop into.
        // A `*` in the last component settles that question by itself: it is a
        // name mask (see `ops::expand_name_mask`), never a directory, for any
        // number of sources. Decided without asking the filesystem, so what a
        // wildcard means cannot depend on whether a directory literally named
        // `*` happens to exist.
        let masked = !ends_with_sep && target.file_name().contains('*');
        let target_is_dir =
            !masked && dst_fs.stat(&target).await.map(|e| e.is_dir_like()).unwrap_or(false);
        let rename = masked || (sources.len() == 1 && !ends_with_sep && !target_is_dir);
        let (dst_dir, dst_name) = match (rename, target.parent()) {
            (true, Some(parent)) => (parent, Some(target.file_name())),
            _ => (target, None),
        };

        // Only the local backend needs (and supports) creating the directory up
        // front; remote/other backends copy into an existing directory.
        if dst_dir.scheme == "file"
            && let Err(e) = tokio::fs::create_dir_all(dst_dir.as_path()).await
        {
            self.show_error(format!("Cannot create destination: {e}"));
            return;
        }

        // Land the cursor on the moved/renamed item afterwards. Prefer the active
        // panel (an in-place rename lands there, and both panels may show the same
        // directory), falling back to whichever panel shows the destination.
        if sources.len() == 1 {
            let own = sources[0].file_name();
            let name = match &dst_name {
                Some(mask) => crate::ops::expand_name_mask(mask, &own),
                None => own,
            };
            let idx = if self.panels[active].cwd == dst_dir {
                Some(active)
            } else {
                self.panels.iter().position(|p| p.cwd == dst_dir)
            };
            if let Some(idx) = idx {
                self.pending_focus = Some((idx, name));
            }
        }

        self.start_op(kind, sources, Some(dst_fs), Some(dst_dir), dst_name);
    }

    /// The name of the surviving entry the cursor should land on after a delete:
    /// the next entry at or below the cursor (so the cursor moves *down* onto the
    /// following file), falling back to the nearest entry above when the deleted
    /// items were last in the listing. `..` and entries being deleted are skipped.
    pub(in crate::app::state) fn delete_anchor(&self, targets: &[VfsPath]) -> Option<String> {
        let doomed: HashSet<String> = targets.iter().map(|t| t.file_name()).collect();
        let p = &self.panels[self.active];
        let surviving = |i: usize| {
            let name = &p.entries[i].name;
            (name != ".." && !doomed.contains(name)).then(|| name.clone())
        };
        (p.cursor..p.entries.len())
            .find_map(&surviving)
            .or_else(|| (0..p.cursor).rev().find_map(&surviving))
    }

    /// If any of `targets` has a non-UTF-8 (lossily-decoded) name, refuse the
    /// operation with a clear message and return `true`. Prevents copy/move/
    /// delete/rename from acting on the wrong (or a nonexistent) path — see
    /// [`VfsPath::has_lossy_name`].
    pub(in crate::app::state) fn refuse_lossy(&mut self, targets: &[VfsPath]) -> bool {
        if let Some(bad) = targets.iter().find(|t| t.has_lossy_name()) {
            self.show_error(format!(
                "\"{}\" has a name that isn't valid UTF-8; rename it from a shell before operating on it",
                bad.file_name()
            ));
            true
        } else {
            false
        }
    }

    pub(in crate::app::state) fn start_op(
        &mut self,
        kind: OpKind,
        sources: Vec<VfsPath>,
        dst_fs: Option<std::sync::Arc<dyn crate::vfs::Vfs>>,
        dst_dir: Option<VfsPath>,
        dst_name: Option<String>,
    ) {
        if sources.is_empty() {
            return;
        }
        if self.refuse_lossy(&sources) {
            return;
        }
        // For a delete or trash, remember the surviving entry that follows the
        // doomed ones so the cursor lands there (not at the top) once the
        // listing reloads.
        if matches!(kind, OpKind::Delete | OpKind::Trash) {
            let active = self.active;
            self.pending_focus = self.delete_anchor(&sources).map(|n| (active, n));
        }
        let id = self.next_task_id;
        self.next_task_id += 1;
        // The sources are the active panel's marked set (or its cursor entry), so
        // that panel's selection is the one to drop once the op finishes.
        self.op_source.insert(id, self.active);
        let verb = match kind {
            OpKind::Copy => "Copying",
            OpKind::Move => "Moving",
            OpKind::Delete => "Deleting",
            OpKind::Trash => "Trashing",
            OpKind::Sync => "Synchronizing",
        };
        // Remote backend schemes this op touches, so a later "To background" can
        // reopen a browsing connection for FTP (which blocks while transferring).
        let mut schemes: Vec<String> = Vec::new();
        let src_scheme = self.panels[self.active].cwd.scheme.clone();
        if src_scheme != "file" {
            schemes.push(src_scheme);
        }
        if let Some(d) = &dst_dir
            && d.scheme != "file"
            && !schemes.contains(&d.scheme)
        {
            schemes.push(d.scheme.clone());
        }
        let req = OpRequest {
            kind,
            src_fs: self.panels[self.active].backend.clone(),
            sources,
            dst_fs,
            dst_dir,
            dst_name,
            overwrite_all: !self.config.confirm_overwrite,
            steps: Vec::new(), // only OpKind::Sync carries a plan
        };
        let handle = spawn_op(id, req, self.tx.clone());
        self.tasks.insert(id, handle);
        // Track it as a backgroundable transfer (drives the mini bar / list).
        self.task_progress
            .insert(id, BgTransfer { verb, update: None, schemes, chart: SpeedChart::default() });
        let mut pd = ProgressDialog::new(id, verb);
        pd.backgroundable = true;
        self.dialog = Some(Dialog::Progress(pd));
    }

    /// One list row per tracked transfer, ordered by id (stable across updates).
    fn background_rows(&self) -> Vec<BgRow> {
        let mut rows: Vec<BgRow> = self
            .task_progress
            .iter()
            .map(|(id, t)| {
                let (done, total, name) = t
                    .update
                    .as_ref()
                    .map(|u| (u.total_done, u.total_total, u.current_name.clone()))
                    .unwrap_or((0, 0, String::new()));
                let ratio = if total > 0 { done as f64 / total as f64 } else { 0.0 };
                let label = if name.is_empty() {
                    t.verb.to_string()
                } else {
                    format!("{}  {name}", t.verb)
                };
                BgRow { id: *id, label, ratio }
            })
            .collect();
        rows.sort_by_key(|r| r.id);
        rows
    }

    /// Send the user's permission-denied answer back to the paused engine and
    /// restore the operation's progress dialog.
    pub(in crate::app::state) fn answer_privilege(&mut self, id: TaskId, decision: PrivDecision) {
        if let Some(h) = self.tasks.get(&id) {
            let _ = h.reply.try_send(TaskReply::Privilege(decision));
        }
        self.dialog = self.stashed_progress.take().map(Dialog::Progress);
        self.prompt_answered();
    }

    /// Open the "Background operations" list of running transfers.
    pub(in crate::app::state) fn open_background_ops(&mut self) {
        let rows = self.background_rows();
        if rows.is_empty() {
            self.show_info("Background operations", "No background operations are running.");
            return;
        }
        self.dialog = Some(Dialog::BackgroundOps(BackgroundOpsDialog::new(rows)));
    }

    /// Refresh the open "Background operations" list from the latest progress so
    /// its bars advance live. Closes the list once no transfers remain.
    pub(in crate::app::state) fn refresh_background_ops(&mut self) {
        if !matches!(self.dialog, Some(Dialog::BackgroundOps(_))) {
            return;
        }
        let rows = self.background_rows();
        if rows.is_empty() {
            self.dialog = None;
        } else if let Some(Dialog::BackgroundOps(d)) = &mut self.dialog {
            d.set_rows(rows);
        }
    }

    /// Rebuild a progress dialog for a (possibly backgrounded) transfer from its
    /// latest snapshot — used to foreground it (from the list, or when it hits an
    /// overwrite conflict).
    pub(in crate::app::state) fn progress_dialog_for(&self, id: TaskId) -> ProgressDialog {
        let verb = self.task_progress.get(&id).map(|t| t.verb).unwrap_or("Copying");
        let mut d = ProgressDialog::new(id, verb);
        d.backgroundable = true;
        if let Some(t) = self.task_progress.get(&id) {
            if let Some(u) = t.update.as_ref() {
                d.update(u);
            }
            // Adopt the history the task has been keeping — including whatever it
            // recorded while running in the background — so the chart picks up
            // where it left off rather than starting blank.
            d.chart.clone_from(&t.chart);
        }
        d
    }

    /// Open the multi-rename dialog for the currently *selected* files. Requires
    /// an explicit selection (unlike most ops, it does not fall back to the file
    /// under the cursor).
    pub(in crate::app::state) fn open_multi_rename(&mut self) {
        let p = &self.panels[self.active];
        if p.is_panelized() {
            return self.show_error("Multi rename is not available on search results");
        }
        if p.selection.is_empty() {
            return self.show_error(
                "No files selected. Select files first (Insert, or + to select a group).",
            );
        }
        let sources = p.operation_targets();
        if sources.is_empty() {
            return self.show_error("No files selected.");
        }
        let (date, time) = crate::rename::date_time_now();
        self.rename_gen = self.rename_gen.wrapping_add(1);
        let generation = self.rename_gen;
        self.dialog = Some(Dialog::MultiRename(MultiRenameDialog::new(
            sources.clone(),
            date,
            time,
            generation,
        )));
        self.read_rename_meta(sources, generation);
    }

    /// Read the EXIF and tag values behind the `[EXIF:…]` / `[TAG:…]`
    /// placeholders, in the background.
    ///
    /// The dialog is already up by the time this starts: the preview is drawn
    /// from the first frame, and the metadata columns fill in when the read
    /// lands. Opening a hundred photos would otherwise mean a hundred file
    /// reads before anything appeared.
    ///
    /// Only local files are read. A file on a remote or inside an archive would
    /// have to be fetched whole to reach its EXIF, which is not worth doing for
    /// a preview — those entries simply have no metadata, and a mask that asks
    /// for some expands to nothing.
    fn read_rename_meta(&mut self, sources: Vec<VfsPath>, generation: u64) {
        let tx = self.tx.clone();
        let local: Vec<Option<std::path::PathBuf>> = sources
            .iter()
            .map(|p| (p.scheme == "file").then(|| std::path::PathBuf::from(&p.path)))
            .collect();
        if local.iter().all(Option::is_none) {
            return;
        }
        tokio::spawn(async move {
            let meta = tokio::task::spawn_blocking(move || {
                local.into_iter().map(|p| p.map(read_one_meta).unwrap_or_default()).collect()
            })
            .await
            .unwrap_or_default();
            let _ = tx.send(AppEvent::RenameMetaRead { generation, meta }).await;
        });
    }

    /// Apply a finished metadata read to the dialog that asked for it.
    pub(in crate::app::state) fn apply_rename_meta(
        &mut self,
        generation: u64,
        meta: Vec<crate::rename::FileMeta>,
    ) {
        let Some(Dialog::MultiRename(d)) = self.dialog.as_mut() else { return };
        if d.awaits(generation) {
            d.set_meta(meta);
        }
    }

    /// Apply a batch rename. Renames are done in two phases (each source to a
    /// unique temporary name, then to its final name) so intra-batch
    /// permutations — swaps, rotations, counter renumberings — can't clobber a
    /// not-yet-renamed sibling. Existing files outside the batch are never
    /// overwritten.
    pub(in crate::app::state) async fn do_multi_rename(&mut self, plan: Vec<(VfsPath, String)>) {
        let sources: Vec<VfsPath> = plan.iter().map(|(p, _)| p.clone()).collect();
        if self.refuse_lossy(&sources) {
            return;
        }
        // Drop no-ops (unchanged names).
        let jobs: Vec<(VfsPath, String)> =
            plan.into_iter().filter(|(src, name)| *name != src.file_name()).collect();
        if jobs.is_empty() {
            return;
        }

        // Validate target names.
        for (_, name) in &jobs {
            if name.is_empty() || name.contains('/') || name.contains('\\') {
                return self.show_error(format!("Invalid target name: \"{name}\""));
            }
        }
        // Reject duplicate target names within the batch.
        let mut seen = HashSet::new();
        for (_, name) in &jobs {
            if !seen.insert(name.as_str()) {
                return self.show_error(format!("Two files would be renamed to \"{name}\""));
            }
        }

        let dir = self.panels[self.active].cwd.clone();
        let backend = self.panels[self.active].backend.clone();
        let targets: Vec<VfsPath> = jobs.iter().map(|(_, name)| dir.join(name)).collect();
        let temps: Vec<VfsPath> =
            (0..jobs.len()).map(|i| dir.join(format!(".rc-rename-tmp-{i}"))).collect();

        // Refuse to overwrite an existing file that isn't itself being renamed
        // away (a final name that matches a source is safe — phase 2 handles it).
        let source_names: HashSet<String> = jobs.iter().map(|(s, _)| s.file_name()).collect();
        for (i, (_, name)) in jobs.iter().enumerate() {
            if !source_names.contains(name) && backend.stat(&targets[i]).await.is_ok() {
                return self.show_error(format!("\"{name}\" already exists"));
            }
        }
        // The temporary names must be free, or phase 1 could clobber them.
        for t in &temps {
            if backend.stat(t).await.is_ok() {
                return self.show_error("Temporary rename name is in use; please retry");
            }
        }

        // Phase 1: source → temp. Roll back everything staged on the first error.
        let mut staged = 0;
        let mut phase1_err = None;
        for (i, (src, _)) in jobs.iter().enumerate() {
            if let Err(e) = backend.rename(src, &temps[i]).await {
                phase1_err = Some(format!("Rename failed: {e}"));
                break;
            }
            staged = i + 1;
        }
        if let Some(e) = phase1_err {
            for i in 0..staged {
                let _ = backend.rename(&temps[i], &jobs[i].0).await;
            }
            let _ = self.panels[self.active].reload().await;
            return self.show_error(e);
        }

        // Phase 2: temp → final. Restore the original name if a final fails.
        let mut errors = Vec::new();
        for (i, (src, name)) in jobs.iter().enumerate() {
            if let Err(e) = backend.rename(&temps[i], &targets[i]).await {
                let _ = backend.rename(&temps[i], src).await;
                errors.push(format!("{name}: {e}"));
            }
        }

        self.panels[self.active].selection.clear();
        let _ = self.panels[self.active].reload().await;
        if !errors.is_empty() {
            let shown: Vec<String> = errors.iter().take(8).cloned().collect();
            let more = errors.len().saturating_sub(shown.len());
            let mut msg = format!("{} rename(s) failed:\n{}", errors.len(), shown.join("\n"));
            if more > 0 {
                msg.push_str(&format!("\n… and {more} more"));
            }
            self.show_error(msg);
        }
    }

    pub(in crate::app::state) fn open_compress(&mut self) {
        let p = &self.panels[self.active];
        if p.cwd.is_archive() {
            return self.show_error("Compress from a local directory");
        }
        let sources = p.operation_targets();
        if sources.is_empty() {
            return;
        }
        self.dialog = Some(Dialog::Input(InputDialog::new(
            "Compress",
            "Archive name (.zip .7z .tar.gz .tar.bz2 .tar.xz .tar.zst):",
            "archive.tar.gz",
            InputPurpose::Compress(sources),
        )));
    }

    pub(in crate::app::state) fn start_compress(&mut self, sources: Vec<VfsPath>, name: String) {
        let format = match ArchiveFormat::from_name(&name) {
            // RAR, plain .zst, .deb and .rpm are all readable but not
            // creatable, each for its own reason; one guard covers them.
            Some(f) if !f.writable() => {
                return self.show_error("This archive format can be read but not created");
            }
            Some(f) => f,
            None => {
                return self
                    .show_error("Unknown type (use .zip .7z .tar.gz .tar.bz2 .tar.xz .tar.zst)");
            }
        };
        let dest = self.panels[self.active].cwd.path.join(&name);
        let local: Vec<PathBuf> = sources.iter().map(|s| s.path.clone()).collect();
        self.spawn_archive_op("Compressing", move || {
            archive::create_archive(format, &dest, &local)
        });
    }

    /// Start a bulk add of local files into an archive. Because the rebuild is
    /// one indivisible pass there is no per-file overwrite prompt to fall back
    /// on, so the members it would replace are looked up first and confirmed in
    /// one question — the archive equivalent of the engine's overwrite dialog.
    pub(in crate::app::state) fn begin_archive_add(&mut self, req: ArchiveAdd) {
        let Some(container) = req.dest.container.clone() else {
            return self.show_error("Destination is not an archive");
        };
        if self.refuse_lossy(&req.sources) {
            return;
        }
        if !self.config.confirm_overwrite {
            return self.run_archive_add(req);
        }
        let dest_inner = req.dest.path.to_string_lossy().into_owned();
        let local: Vec<PathBuf> = req.sources.iter().map(|s| s.path.clone()).collect();
        let tx = self.tx.clone();
        // Listing a big archive is not instant (a .tar.gz has to be decompressed
        // to be read at all), so the scan runs off the UI thread behind a
        // spinner rather than freezing the panels.
        self.dialog = Some(Dialog::Busy(BusyDialog::new("Please wait", "Checking the archive…")));
        tokio::spawn(async move {
            let conflicts = match tokio::task::spawn_blocking(move || {
                archive::add_conflicts(&container, &dest_inner, &local)
            })
            .await
            {
                Ok(Ok(names)) => Ok(names),
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            let _ =
                tx.send(AppEvent::ArchiveAddChecked { conflicts, request: Box::new(req) }).await;
        });
    }

    /// Perform the rebuild for a confirmed [`ArchiveAdd`].
    pub(in crate::app::state) fn run_archive_add(&mut self, req: ArchiveAdd) {
        let Some(container) = req.dest.container.clone() else {
            return self.show_error("Destination is not an archive");
        };
        let dest_inner = req.dest.path.to_string_lossy().into_owned();
        let local: Vec<PathBuf> = req.sources.iter().map(|s| s.path.clone()).collect();
        let is_move = matches!(req.kind, OpKind::Move);
        self.spawn_archive_op("Updating archive", move || {
            archive::add_to_archive(&container, &dest_inner, &local)?;
            if is_move {
                for s in &local {
                    let _ = remove_local(s);
                }
            }
            Ok(())
        });
    }

    pub(in crate::app::state) fn start_archive_remove(&mut self, targets: Vec<VfsPath>) {
        let Some(container) = targets.first().and_then(|t| t.container.clone()) else {
            return;
        };
        let active = self.active;
        self.pending_focus = self.delete_anchor(&targets).map(|n| (active, n));
        let set: HashSet<String> =
            targets.iter().map(|t| t.path.to_string_lossy().into_owned()).collect();
        self.spawn_archive_op("Updating archive", move || {
            archive::remove_from_archive(&container, &set)
        });
    }

    /// Spawn a blocking archive mutation; shows a progress dialog and reloads
    /// panels when it finishes (via the usual `TaskDone` path).
    fn spawn_archive_op<F>(&mut self, verb: &'static str, f: F)
    where
        F: FnOnce() -> crate::util::Result<()> + Send + 'static,
    {
        let id = self.next_task_id;
        self.next_task_id += 1;
        // Compress / archive-add / archive-remove all act on the active panel's
        // marked set, so its selection is the one to drop when the op finishes.
        self.op_source.insert(id, self.active);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let outcome = match tokio::task::spawn_blocking(f).await {
                Ok(Ok(())) => TaskOutcome::Done,
                Ok(Err(e)) => TaskOutcome::Failed(e.to_string()),
                Err(e) => TaskOutcome::Failed(e.to_string()),
            };
            let _ = tx.send(AppEvent::TaskDone { id, outcome }).await;
        });
        self.dialog = Some(Dialog::Progress(ProgressDialog::new(id, verb)));
    }
}

/// Everything a mask can reach inside one local file: a photo's EXIF, an audio
/// file's tags. Blocking, so it is called on the blocking pool.
///
/// Only the head of an image is read — EXIF sits at the front of a JPEG, and a
/// full-resolution photo is not worth pulling into memory to find a date.
fn read_one_meta(path: std::path::PathBuf) -> crate::rename::FileMeta {
    let mut meta = crate::rename::FileMeta::default();
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if crate::util::img::is_image_name(&name)
        && let Some(bytes) = read_file_head(&path, EXIF_HEAD_BYTES)
    {
        meta.extend(
            crate::rename::EXIF_PREFIX.trim_end_matches(':'),
            crate::util::img::exif_fields(&bytes),
        );
    }
    if crate::tags::is_taggable_name(&name) {
        meta.extend(
            crate::rename::TAG_PREFIX.trim_end_matches(':'),
            crate::tags::rename_fields(&path),
        );
    }
    meta
}

/// How much of an image is read looking for its EXIF block. Enough for the
/// metadata (which precedes the image data) without touching the pixels.
const EXIF_HEAD_BYTES: usize = 256 * 1024;

/// The first `n` bytes of `path`, or nothing if it cannot be read.
fn read_file_head(path: &std::path::Path, n: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.by_ref().take(n as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}
