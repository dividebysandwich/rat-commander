//! Find-file and editor search/replace.

use super::*;

impl AppState {
    pub(in crate::app::state) fn open_find_dialog(&mut self) {
        // Prefill the backend-relative path (no "scheme://"): for a remote panel
        // it's the remote start directory, interpreted on that backend.
        let start = self.panels[self.active].cwd.path.to_string_lossy().into_owned();
        self.dialog = Some(Dialog::Find(FindDialog::new(start)));
    }

    /// Build the search/replace dialog, prefilled (and marked) with the app-wide
    /// remembered terms — in Hex mode when whichever view is open is showing a
    /// hex dump. Shared by the editor (F7/F4) and the viewer (F7), so both offer
    /// the same modes and options.
    pub(in crate::app::state) fn search_dialog(&self, replace: bool) -> SearchReplaceDialog {
        let m = &self.search_memory;
        let hex = self.editor.as_ref().is_some_and(|e| e.is_hex())
            || self.viewer.as_ref().is_some_and(|v| v.is_hex());
        if hex {
            SearchReplaceDialog::new_hex(replace, m.hex_search.clone(), m.replacement.clone())
        } else {
            SearchReplaceDialog::new(replace, m.search.clone(), m.replacement.clone())
        }
    }

    pub(in crate::app::state) fn apply_search_replace(&mut self, p: SearchReplaceParams) {
        // Remember the terms app-wide so future search dialogs (this file or the
        // next) reopen prefilled with them.
        if p.hex {
            self.search_memory.hex_search = p.search.clone();
        } else {
            self.search_memory.search = p.search.clone();
        }
        if p.replace {
            self.search_memory.replacement = p.replacement.clone();
        }
        // The viewer shares the dialog; it only ever searches (never replaces).
        if let Some(v) = self.viewer.as_mut() {
            v.apply_search(&p);
            return;
        }
        if let Some(ed) = self.editor.as_mut() {
            if ed.is_hex() {
                if p.in_selection {
                    ed.set_status("\"In selection\" is not available in hex mode");
                    return;
                }
                ed.apply_hex_search_replace(
                    p.replace,
                    &p.search,
                    &p.replacement,
                    p.hex,
                    p.backwards,
                );
                return;
            }
            // Hexadecimal terms name bytes; in text mode they are searched
            // for as the text those bytes are in this file's encoding.
            let (search, replacement, regex) = if p.hex {
                match ed.hex_terms_as_text(&p.search, &p.replacement, p.replace) {
                    Some((s, r)) => (s, r, false),
                    None => return,
                }
            } else {
                (p.search.clone(), p.replacement.clone(), p.regex)
            };
            ed.set_search_in_selection(p.in_selection);
            ed.apply_search_replace(
                p.replace,
                &search,
                &replacement,
                regex,
                p.case_sensitive,
                p.whole_words,
                p.backwards,
                p.find_all,
            );
        }
    }

    /// Launch a cancellable find-file search; a progress dialog shows the
    /// current path and lets the user abort. Results arrive via `FindDone`.
    pub(in crate::app::state) fn start_find(&mut self, p: FindParams) {
        let matcher = match crate::panel::selection::NameMatcher::build(
            &p.file_name,
            p.case_sensitive,
            p.shell,
        ) {
            Ok(m) => m,
            Err(e) => return self.show_error(format!("Invalid pattern: {e}")),
        };
        // Reject an unusable content pattern here rather than in the walker, where
        // it would just silently find nothing.
        if !p.content.is_empty()
            && crate::viewer::search::Needle::build(
                &p.content,
                p.regex_content,
                p.case_sensitive,
                false,
                false,
            )
            .is_none()
        {
            return self.show_error("Invalid content pattern");
        }
        let cwd = self.panels[self.active].cwd.clone();
        let backend = self.panels[self.active].backend.clone();
        // Non-local backends (remote, archives) are searched by name only via the
        // VFS — content search isn't reasonable over the network.
        let on_vfs = cwd.scheme != "file";

        let id = self.next_task_id;
        self.next_task_id += 1;
        let cancel = CancelToken::new();
        // Find tasks never prompt for overwrite; an unused reply channel keeps
        // the handle shape uniform.
        let (reply, _reply_rx) = tokio::sync::mpsc::channel(1);
        self.tasks.insert(id, TaskHandle { id, cancel: cancel.clone(), reply });
        self.dialog = Some(Dialog::Progress(ProgressDialog::find(id)));

        let progress = move |tx2: AppSender, cur: String, found: usize| {
            let _ = tx2.try_send(AppEvent::Progress(ProgressUpdate {
                id,
                verb: "Searching",
                current_name: cur,
                file_done: 0,
                file_total: 0,
                total_done: 0,
                total_total: 0,
                files_done: found as u64,
                files_total: 0,
            }));
        };

        let tx = self.tx.clone();
        if on_vfs {
            // Remote / archive: walk the backend by name only.
            let start = if p.start_at.trim().is_empty() {
                cwd.clone()
            } else {
                VfsPath {
                    scheme: cwd.scheme.clone(),
                    path: PathBuf::from(p.start_at.trim()),
                    container: cwd.container.clone(),
                }
            };
            let (recursive, skip_hidden) = (p.recursive, p.skip_hidden);
            tokio::spawn(async move {
                let tx2 = tx.clone();
                let results = find_files_vfs(
                    &backend,
                    start,
                    &matcher,
                    recursive,
                    skip_hidden,
                    &cancel,
                    |cur, found| progress(tx2.clone(), cur, found),
                )
                .await;
                let _ = tx.send(AppEvent::FindDone { id, results }).await;
            });
        } else {
            // Local: the existing blocking walker (supports content search).
            let start = if p.start_at.trim().is_empty() {
                cwd.path.clone()
            } else {
                PathBuf::from(&p.start_at)
            };
            tokio::spawn(async move {
                let tx2 = tx.clone();
                let results = tokio::task::spawn_blocking(move || {
                    find_files(&start, &p, &matcher, &cancel, |cur, found| {
                        progress(tx2.clone(), cur, found)
                    })
                    .into_iter()
                    .map(|(path, line)| {
                        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                        crate::app::event::FindHit { path: VfsPath::local(path), size, line }
                    })
                    .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                let _ = tx.send(AppEvent::FindDone { id, results }).await;
            });
        }
    }

    /// Panelize find-file results (with a `..` entry that returns to browsing).
    /// Results may be local or remote; the panel keeps the backend the matches
    /// live on so navigating into a result — or back out via `..` — works.
    pub(in crate::app::state) fn panelize_results(
        &mut self,
        results: Vec<crate::app::event::FindHit>,
    ) {
        if results.is_empty() {
            return self.show_error("No files found");
        }
        // Remember where each content hit was, so opening a result in the viewer
        // lands on the matching line. Replaced wholesale: these belong to the
        // search we are panelizing now.
        self.find_hit_lines.clear();
        for hit in &results {
            if let Some(line) = hit.line {
                self.find_hit_lines.insert(hit.path.display(), line);
            }
        }
        let cwd = self.panels[self.active].cwd.clone();
        let mut entries = vec![VfsEntry {
            name: "..".to_string(),
            kind: VfsKind::Dir,
            size: 0,
            mtime: None,
            atime: None,
            ctime: None,
            btime: None,
            inode: None,
            mode: None,
            uid: None,
            gid: None,
            symlink_target: None,
            symlink_broken: false,
            symlink_dir: false,
        }];
        let mut vpaths = vec![cwd]; // dummy path paired with ".."
        for crate::app::event::FindHit { path, size, .. } in results {
            entries.push(VfsEntry {
                name: path.path.to_string_lossy().into_owned(),
                kind: VfsKind::File,
                size,
                mtime: None,
                atime: None,
                ctime: None,
                btime: None,
                inode: None,
                mode: None,
                uid: None,
                gid: None,
                symlink_target: None,
                symlink_broken: false,
                symlink_dir: false,
            });
            vpaths.push(path);
        }
        // Resolve the backend the results live on (local or the remote session).
        let backend = vpaths
            .get(1)
            .and_then(|p| self.registry.resolve(p).ok())
            .unwrap_or_else(|| self.registry.local());
        let p = &mut self.panels[self.active];
        p.backend = backend;
        p.set_results(entries, vpaths);
    }
}
