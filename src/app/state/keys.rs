//! Key dispatch: menu/panel/global key routing and directory navigation.

use super::*;

impl AppState {
    /// Top-level key entry point. Implements Midnight-Commander-style Esc-prefix
    /// function-key aliases (Esc-1..Esc-9 => F1..F9, Esc-0 => F10) before
    /// dispatching to the active mode. The aliases are active in the base modes
    /// (panels, editor, viewer); dialogs and the pulldown menu keep Esc as an
    /// immediate cancel.
    pub async fn handle_key(&mut self, key: KeyEvent) -> Flow {
        // Any key restarts the idle count — and, over the screensaver, does
        // nothing but take it down: the Esc or Enter that wakes the screen must
        // not also abort the copy still running behind it.
        self.last_input = Instant::now();
        if self.saver.is_some() {
            self.stop_saver();
            return Flow::Continue;
        }
        // An active quick search captures every key (including Alt+letter, so a
        // held-Alt sequence like Alt+H+I+G extends the query rather than each
        // Alt+letter restarting it). Esc/Enter/other keys exit it via its handler.
        if self.quick_search.is_some() && self.in_panel_mode() {
            return self.handle_quick_search_key(key).await;
        }

        // Esc-prefix function-key aliases (Esc-1..Esc-9 => F1..F9, Esc-0 => F10)
        // are active in the base modes (panels, editor, viewer); dialogs and the
        // pulldown menu keep Esc as an immediate cancel.
        let prefixable = self.dialog.is_none()
            && self.menu.is_none()
            && !self
                .editor
                .as_ref()
                .is_some_and(|e| e.menu_open() || e.editing_cell() || e.editing_template_value());
        if prefixable {
            if self.pending_esc.take().is_some() {
                // The previous key was a lone Esc; this key completes the
                // sequence. A digit becomes the matching function key.
                if let Some(n) = fkey_for_code(key.code) {
                    return self.route_key(synth_fkey(n)).await;
                }
                // Otherwise deliver the held Esc, then this key normally.
                let _ = self.route_key(esc_key()).await;
                return self.route_key(key).await;
            }
            if key.code == KeyCode::Esc && key.modifiers.is_empty() {
                // Hold the Esc; the next key (or a tick timeout) resolves it.
                self.pending_esc = Some(Instant::now());
                return Flow::Continue;
            }
            // Fast path: terminals send Esc+digit pressed together as Alt+digit.
            if key.modifiers.contains(KeyModifiers::ALT)
                && let Some(n) = fkey_for_code(key.code)
            {
                return self.route_key(synth_fkey(n)).await;
            }
        }

        // In the base panel view: Alt-S / Ctrl-S start a quick search with an
        // empty box (Midnight-Commander style); the letters typed afterward build
        // the query. Alt + a menu letter opens that top menu, and Alt alone arms
        // the menu-bar hotkey hint (cleared by the next non-Alt key). Alt+F1/F2
        // drive pickers are F-key codes handled in handle_panel_key, not here.
        if self.in_panel_mode() {
            let alt = key.modifiers.contains(KeyModifiers::ALT);
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            // `alt != ctrl` = exactly one held, so AltGr (Ctrl+Alt, a composing
            // key on some layouts) still types normally.
            if (alt != ctrl) && matches!(key.code, KeyCode::Char('s' | 'S')) {
                self.alt_hint = false;
                self.start_quick_search_empty();
                return Flow::Continue;
            }
            self.alt_hint = alt;
            if alt
                && let KeyCode::Char(c) = key.code
                && let Some(idx) = menu_title_index(c)
                // Alt-F is word-forward while editing a non-empty command line;
                // it only opens the File menu when the line is empty.
                && (c != 'f' || self.cmd.is_empty())
                // Alt-O belongs to "show this directory on the other panel"; the
                // Options menu keeps Alt-Shift-O (and F9), since `menu_title_index`
                // lower-cases and so still matches the shifted letter.
                && c != 'o'
            {
                self.menu = Some(
                    MenuBarState::new(idx, &self.session_list(), self.side_remote())
                        .with_sort(self.panel_sorts())
                        .with_dotfiles(self.panel_hide_dotfiles()),
                );
                self.alt_hint = false;
                return Flow::Continue;
            }
        } else {
            self.alt_hint = false;
        }
        self.route_key(key).await
    }

    /// Whether the base two-panel view has focus (no dialog, menu, or
    /// full-screen overlay is up) — i.e. the menu bar is visible and idle.
    fn in_panel_mode(&self) -> bool {
        self.dialog.is_none()
            && self.menu.is_none()
            && self.editor.is_none()
            && self.viewer.is_none()
            && self.procview.is_none()
            && self.diskview.is_none()
            && self.diffview.is_none()
            && self.hexdiff.is_none()
            && self.mountview.is_none()
            && self.netview.is_none()
            && self.theme_editor.is_none()
    }

    /// Deliver a held Esc once its function-key window has elapsed without a
    /// following key (called from the event loop's tick).
    pub async fn flush_expired_esc(&mut self) -> Flow {
        if let Some(t) = self.pending_esc
            && t.elapsed() >= ESC_PREFIX_TIMEOUT
        {
            self.pending_esc = None;
            return self.route_key(esc_key()).await;
        }
        Flow::Continue
    }

    async fn route_key(&mut self, key: KeyEvent) -> Flow {
        if self.dialog.is_some() {
            let res = self.dialog.as_mut().unwrap().handle_key(key);
            // Live theme/language preview from the settings form.
            self.preview_settings_choices();
            return self.handle_dialog_result(res).await;
        }
        if self.editor.is_some() {
            let signal = self.editor.as_mut().unwrap().handle_key(key);
            // Ctrl-C / Ctrl-X also put the block on the system clipboard. The
            // editor only records the wish; the escape sequence is written here,
            // outside its state machine.
            if let Some(text) = self.editor.as_mut().unwrap().take_pending_clip() {
                self.copy_to_system_clipboard(&text);
            }
            self.apply_editor_signal(signal).await;
            return Flow::Continue;
        }
        if self.viewer.is_some() {
            let sig = self.viewer.as_mut().unwrap().handle_key(key);
            // Remember a committed search app-wide (prefills future prompts).
            if let Some(v) = self.viewer.as_ref() {
                self.search_memory.viewer_query = v.search_seed().to_string();
            }
            self.apply_viewer_signal(sig).await;
            return Flow::Continue;
        }
        if let Some(pv) = self.procview.as_mut() {
            match pv.handle_key(key) {
                ProcSignal::Stay => {}
                ProcSignal::Close => self.procview = None,
                ProcSignal::Kill { pid, name, force } => {
                    self.dialog = Some(Dialog::Confirm(ConfirmDialog::kill(pid, &name, force)));
                }
            }
            return Flow::Continue;
        }
        if self.diskview.is_some() {
            let sig = self.diskview.as_mut().unwrap().handle_key(key);
            self.apply_disk_signal(sig).await;
            return Flow::Continue;
        }
        if let Some(nv) = self.netview.as_mut() {
            match nv.handle_key(key) {
                NetSignal::Stay => {}
                NetSignal::Close => self.netview = None,
                NetSignal::Refresh => self.start_network_scan(),
                NetSignal::Kill { pid, program, force } => {
                    self.dialog = Some(Dialog::Confirm(ConfirmDialog::kill(pid, &program, force)));
                }
                NetSignal::ResolveDns(ip) => self.start_reverse_dns(ip),
            }
            return Flow::Continue;
        }
        if self.diffview.is_some() {
            match self.diffview.as_mut().unwrap().handle_key(key) {
                DiffSignal::Stay => {}
                DiffSignal::Close => self.diffview = None,
                DiffSignal::Save => {
                    self.dialog = Some(Dialog::Confirm(ConfirmDialog::save_diff()));
                }
                DiffSignal::ConfirmQuit => {
                    self.dialog = Some(Dialog::Confirm(ConfirmDialog::diff_quit()));
                }
                DiffSignal::StageHunk => self.stage_hunk_under_cursor().await,
                DiffSignal::DiscardHunk => self.confirm_discard_hunk(),
                DiffSignal::UnstageFile => self.unstage_diff_file(),
            }
            return Flow::Continue;
        }
        if let Some(hd) = self.hexdiff.as_mut() {
            match hd.handle_key(key) {
                HexDiffSignal::Stay => {}
                HexDiffSignal::Close => self.hexdiff = None,
                HexDiffSignal::Goto => {
                    let at = format!("0x{:X}", hd.cursor);
                    self.dialog = Some(Dialog::Input(InputDialog::new(
                        "Goto",
                        "Offset",
                        at,
                        InputPurpose::HexDiffGoto,
                    )));
                }
            }
            return Flow::Continue;
        }
        if self.mountview.is_some() {
            let sig = self.mountview.as_mut().unwrap().handle_key(key);
            self.apply_mount_signal(sig).await;
            return Flow::Continue;
        }
        if self.theme_editor.is_some() {
            let sig = self.theme_editor.as_mut().unwrap().handle_key(key);
            self.apply_theme_editor_signal(sig);
            return Flow::Continue;
        }
        if self.menu.is_some() {
            return self.handle_menu_key(key).await;
        }
        self.handle_panel_key(key).await
    }

    async fn handle_menu_key(&mut self, key: KeyEvent) -> Flow {
        let signal = self.menu.as_mut().unwrap().handle_key(key);
        match signal {
            MenuSignal::Stay => Flow::Continue,
            MenuSignal::Close => {
                self.menu = None;
                Flow::Continue
            }
            MenuSignal::Activate(action) => {
                self.menu = None;
                self.run_menu_action(action).await
            }
        }
    }

    pub(in crate::app::state) async fn run_menu_action(&mut self, action: MenuAction) -> Flow {
        match action {
            MenuAction::Separator => {}
            MenuAction::View => return self.open_view().await,
            MenuAction::Edit => return self.open_edit().await,
            MenuAction::Copy => self.open_transfer_dialog(OpKind::Copy),
            MenuAction::Move => self.open_transfer_dialog(OpKind::Move),
            MenuAction::MultiRename => self.open_multi_rename(),
            MenuAction::Mkdir => self.open_mkdir(),
            MenuAction::Delete => self.open_delete_dialog(false),
            MenuAction::Chmod => self.open_chmod(),
            MenuAction::Chown => self.open_chown(),
            MenuAction::Symlink => self.open_symlink(),
            MenuAction::Compress => self.open_compress(),
            MenuAction::Checksum => self.open_checksum(),
            MenuAction::SendFile => self.send_file(),
            MenuAction::ReceiveFiles => self.receive_files(),
            MenuAction::Screensaver => self.start_saver(),
            MenuAction::CopyToClipboard(what) => self.copy_paths_to_clipboard(what),
            // The Git submenu's parent never acts on its own — opening it is
            // handled inside the menu bar.
            MenuAction::GitMenu | MenuAction::SortMenu => {}
            MenuAction::GitStatus
            | MenuAction::GitBrowseRev
            | MenuAction::GitLog
            | MenuAction::GitDiff
            | MenuAction::GitStage
            | MenuAction::GitAdd
            | MenuAction::GitUnstage
            | MenuAction::GitRemove
            | MenuAction::GitRestore
            | MenuAction::GitCommit
            | MenuAction::GitStash
            | MenuAction::GitStashList
            | MenuAction::GitFetch
            | MenuAction::GitPull
            | MenuAction::GitPush
            | MenuAction::GitSync
            | MenuAction::GitCheckout
            | MenuAction::GitReset
            | MenuAction::GitInit
            | MenuAction::GitClone => self.git_action(action).await,
            MenuAction::BackgroundOps => self.open_background_ops(),
            MenuAction::SelectGroup => self.open_select_group(true),
            MenuAction::UnselectGroup => self.open_select_group(false),
            MenuAction::Invert => self.invert_selection(),
            MenuAction::SetFormat(side, fmt) => self.set_format(side, fmt).await,
            MenuAction::SetSort(side, key) => {
                self.panels[side].sort.key = key;
                self.panels[side].resort();
            }
            MenuAction::ToggleReverse(side) => {
                self.panels[side].sort.reverse = !self.panels[side].sort.reverse;
                self.panels[side].resort();
            }
            MenuAction::ToggleDirsFirst(side) => {
                self.panels[side].sort.dirs_first = !self.panels[side].sort.dirs_first;
                self.panels[side].resort();
            }
            MenuAction::ToggleHidden(side) => self.toggle_dotfiles(side).await,
            MenuAction::SwapPanels => self.panels.swap(0, 1),
            MenuAction::Refresh => self.reload_all().await,
            MenuAction::ToggleSplit => self.split = self.split.toggle(),
            MenuAction::TogglePanelHidden(side) => self.toggle_panel_hidden(side),
            MenuAction::ToggleHalfHeight => self.toggle_half_height(),
            MenuAction::FindFile => self.open_find_dialog(),
            MenuAction::PanelizeCommand => self.open_panelize_dialog(),
            MenuAction::FindDuplicates => {
                self.dialog = Some(Dialog::Form(FormDialog::find_duplicates()))
            }
            MenuAction::ProcExplorer => self.open_proc_explorer(),
            MenuAction::DiskExplorer => self.open_disk_explorer(),
            MenuAction::DiskManager => self.mountview = Some(MountView::new()),
            MenuAction::NetworkConnections => self.open_network_prompt(),
            MenuAction::CompareDirs => self.dialog = Some(Dialog::Compare(CompareDialog::new())),
            MenuAction::SyncDirs => self.open_sync(),
            MenuAction::CompareFiles => self.open_compare_files().await,
            MenuAction::CommandPalette => self.open_command_palette(),
            MenuAction::Hotlist => self.open_hotlist(),
            MenuAction::PanelFilter => self.open_panel_filter(),
            MenuAction::DirHistory => self.open_dir_history(),
            MenuAction::SyncPanels => self.sync_other_panel().await,
            MenuAction::ChdirOther => self.chdir_other_panel().await,
            MenuAction::Connect(side, proto) => {
                if self.other_panel_is_remote(side) {
                    self.show_error(
                        "The other panel is already remote — one panel must stay local."
                            .to_string(),
                    );
                } else {
                    self.dialog = Some(Dialog::Form(FormDialog::connect(
                        proto,
                        side,
                        self.config.recent_remotes.clone(),
                    )));
                }
            }
            MenuAction::Disconnect(side) => self.go_local(side).await,
            MenuAction::SwitchSession(side, id) => self.switch_to_session(side, id).await,
            MenuAction::DisconnectSession(id) => self.ask_disconnect_session(id),
            MenuAction::Drive(side) => self.open_drive_dialog(side),
            MenuAction::Settings => self.open_settings(),
            MenuAction::Confirmations => self.open_settings_at(SettingsTab::Confirmations),
            MenuAction::EditThemes => self.open_edit_themes(),
            MenuAction::EditExtensions => self.open_edit_extensions(),
            MenuAction::EditUserMenu => self.open_edit_user_menu(),
            MenuAction::Quit => return self.request_quit(),
        }
        Flow::Continue
    }

    pub(in crate::app::state) async fn handle_panel_key(&mut self, key: KeyEvent) -> Flow {
        // An active quick search captures all keys until Esc/Enter/exit.
        if self.quick_search.is_some() {
            return self.handle_quick_search_key(key).await;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // Alt-F1 / Alt-F2 open the drive/connection picker for the left/right panel.
        if key.modifiers.contains(KeyModifiers::ALT) {
            match key.code {
                KeyCode::F(1) => {
                    self.open_drive_dialog(0);
                    return Flow::Continue;
                }
                KeyCode::F(2) => {
                    self.open_drive_dialog(1);
                    return Flow::Continue;
                }
                _ => {}
            }
        }

        // Whether the command line exists at all; when it's hidden (Ctrl-F5)
        // none of the keys below may touch it, and plain characters start a
        // quick search instead (Midnight-Commander style).
        let cmdline = self.config.command_prompt;

        // Emacs/readline editing of the command line (the same set every dialog
        // input honours). C-E, C-W and Alt-F only edit when the line has text;
        // when empty they keep their panel meaning (reverse sort / cycle view /
        // File menu), handled below and in `handle_key`.
        if cmdline && cmdline_edit_wanted(key, self.cmd.is_empty()) {
            self.cmd.apply_readline(key);
            return Flow::Continue;
        }

        // The Activity log's own keys (Enter, Insert, Delete); its arrows go
        // through the ordinary cursor movement below.
        if self.panels[self.active].activity.is_some() && self.activity_key(key).await {
            return Flow::Continue;
        }

        // The time machine's own keys, checked before the 3D view's so that a
        // scrub is never mistaken for a move between boxes. Kept out of
        // `space3d_key` because these need `&mut self` for the fetch channel.
        if self.panels[self.active].is_space3d() && self.timeline_key(key).await {
            return Flow::Continue;
        }

        // The 3D view claims the arrows (to move between boxes) and the orbit /
        // zoom keys before the normal panel bindings see them.
        if self.panels[self.active].is_space3d() && self.space3d_key(key) {
            return Flow::Continue;
        }

        // A Details view showing audio takes the transport keys while it is the
        // active panel; its own (hidden) listing has no use for them.
        if self.details_audio_key(key) {
            return Flow::Continue;
        }

        // Shift-PageUp / Shift-PageDown scroll the console backdrop through its
        // history while it shows (a panel hidden, or half-height). With the
        // panels covering it they stay the plain page keys, as they always were.
        if key.modifiers == KeyModifiers::SHIFT {
            let back = match key.code {
                KeyCode::PageUp => Some(true),
                KeyCode::PageDown => Some(false),
                _ => None,
            };
            if let Some(back) = back
                && self.scroll_console_page(back)
            {
                return Flow::Continue;
            }
        }

        match key.code {
            // -- Panel visibility (Norton-Commander style) --
            // Ctrl-F1 / Ctrl-F2 hide the left / right panel; Ctrl-F4 toggles the
            // half-height mode. The menu and F-key bars stay on screen throughout.
            // (Ctrl-F3 is avoided: many terminals encode it as `CSI 1;5 R`, which
            // collides with the cursor-position report and is swallowed.)
            KeyCode::F(1) if ctrl => self.toggle_panel_hidden(0),
            KeyCode::F(2) if ctrl => self.toggle_panel_hidden(1),
            KeyCode::F(4) if ctrl => self.toggle_half_height(),
            // Ctrl-F5 shows/hides the command line itself (Midnight Commander
            // has this only as its Layout → "Command prompt" checkbox, with no
            // key of its own, so it joins the Ctrl-F visibility family here).
            KeyCode::F(5) if ctrl => self.toggle_command_prompt(),

            // -- Quit / function keys --
            KeyCode::F(10) => return self.request_quit(),
            // Immediate fallback if F10 is intercepted — but not past running
            // operations without saying they will be aborted.
            KeyCode::Char('q') if ctrl => {
                let running = self.running_ops();
                if running == 0 {
                    return Flow::Quit;
                }
                self.dialog = Some(Dialog::Confirm(ConfirmDialog::quit_running(running)));
            }
            KeyCode::F(1) => self.open_help(),
            KeyCode::F(2) => self.open_user_menu(),
            KeyCode::F(3) => return self.open_view().await,
            // Shift-F4 asks for a name and edits that file in the panel's
            // directory (MC's "Edit new file", with the name typed up front). It
            // has to precede the plain F4 arm, which matches any modifier.
            KeyCode::F(4) if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.open_edit_new_file()
            }
            KeyCode::F(4) => return self.open_edit().await,
            KeyCode::F(5) => self.open_transfer_dialog(OpKind::Copy),
            // Ctrl-F6 opens the multi-rename tool, and so does Shift-F6 when
            // files are marked; with nothing marked Shift-F6 renames the file
            // under the cursor in place (MC's rename). Plain F6 is move.
            KeyCode::F(6)
                if key.modifiers.contains(KeyModifiers::SHIFT)
                    && !ctrl
                    && self.panels[self.active].selection.is_empty() =>
            {
                self.open_rename_in_place()
            }
            KeyCode::F(6) if ctrl || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.open_multi_rename()
            }
            KeyCode::F(6) => self.open_transfer_dialog(OpKind::Move),
            KeyCode::F(7) => self.open_mkdir(),
            // Shift-F8 / Ctrl-F8 delete permanently, plain F8 uses the trash
            // (when it is enabled — otherwise both delete outright). Ctrl-F8 is
            // bound as well because Shift-F8 is not reported by every terminal.
            KeyCode::F(8) if ctrl || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.open_delete_dialog(true)
            }
            KeyCode::F(8) => self.open_delete_dialog(false),
            KeyCode::F(9) => self.open_menu(),

            // -- Panel navigation --
            // The Brief view is column-major (entries fill top-to-bottom, column
            // by column), so a single-step Up/Down moves the cursor *visually*
            // up/down and rolls over to the previous/next column at a column edge.
            KeyCode::Up => {
                let step = self.panels[self.active].vertical_step();
                self.active_panel().move_cursor(-step)
            }
            KeyCode::Down => {
                let step = self.panels[self.active].vertical_step();
                self.active_panel().move_cursor(step)
            }
            // Ctrl-PageUp / Ctrl-PageDown switch tabs — the conventional chord,
            // and the *reliable* one: unlike Ctrl-Tab, terminal emulators do not
            // grab it for their own tab switching. Both must be tested before
            // the unmodified arms below, which match any PageUp/PageDown.
            KeyCode::PageUp if ctrl => self.tab_cycle(self.active, false).await,
            KeyCode::PageDown if ctrl => self.tab_cycle(self.active, true).await,
            KeyCode::PageUp => {
                let p = self.active_panel();
                let step = p.page.max(1) as isize;
                p.move_cursor(-step);
            }
            KeyCode::PageDown => {
                let p = self.active_panel();
                let step = p.page.max(1) as isize;
                p.move_cursor(step);
            }
            KeyCode::Home => self.active_panel().move_home(),
            KeyCode::End => self.active_panel().move_end(),
            // Ctrl-Insert copies to the clipboard — the Norton Commander (and
            // Windows) convention. It has to come first: the plain-Insert arm
            // below ignores modifiers, so it would otherwise swallow this.
            // Alt-C is *not* available: the menu bar claims it for the Command
            // menu before panel keys are ever consulted.
            KeyCode::Insert if ctrl && !alt => {
                self.copy_paths_to_clipboard(crate::ui::menu::ClipTarget::Selection)
            }
            KeyCode::Insert => self.active_panel().toggle_mark_and_advance(),
            // Ctrl-Tab cycles this panel's tabs. It must be tested before the
            // plain Tab arm below, which matches any Tab regardless of modifiers.
            //
            // Treat this as a bonus: Ctrl-Tab is unreliable through no fault of
            // ours. Terminals without the Kitty keyboard protocol cannot encode
            // it at all (they send a bare 0x09, identical to Tab), and several
            // that can — Konsole, GNOME Terminal, Tilix, Terminator — bind it to
            // their *own* tab switching and never forward it. Ctrl-PageUp /
            // Ctrl-PageDown above and Alt-J's picker are the reliable routes.
            KeyCode::Tab if ctrl => {
                let forward = !key.modifiers.contains(KeyModifiers::SHIFT);
                self.tab_cycle(self.active, forward).await;
            }
            KeyCode::BackTab if ctrl => self.tab_cycle(self.active, false).await,
            // Tab flips focus, but never onto a hidden panel.
            KeyCode::Tab => {
                let other = self.other_index();
                if !self.panel_hidden[other] {
                    self.active = other;
                }
            }

            // Directory history: Alt-←/Alt-→ (and MC's Alt-y/Alt-u) step the
            // active panel back / forward through the directories it has visited.
            KeyCode::Left if alt && !ctrl => self.go_back(self.active).await,
            KeyCode::Right if alt && !ctrl => self.go_forward(self.active).await,

            // Alt-Enter copies the name under the cursor onto the command line
            // (nothing to paste into once the line is hidden, so a no-op then —
            // it must still not fall through to "descend").
            KeyCode::Enter if alt => {
                if cmdline {
                    self.insert_name_under_cursor();
                }
            }

            // -- Enter: run command or descend --
            KeyCode::Enter => {
                if cmdline && !self.cmd.is_empty() {
                    let cmd = self.cmd.take();
                    // A built-in `cd` changes the active panel instead of being
                    // run in a (throwaway) subshell where it would have no effect.
                    if let Some(arg) = parse_cd(&cmd) {
                        self.change_dir(&arg).await;
                        return Flow::Continue;
                    }
                    return Flow::RunCommand(cmd);
                }
                if self.panels[self.active].is_tree() {
                    self.tree_enter().await;
                } else if self.panels[self.active].is_space3d() {
                    self.space3d_enter().await;
                } else {
                    return self.enter_dir().await;
                }
            }

            // -- Command-line editing (in the multi-column Brief view, and when
            //    the command line is empty, Left/Right move sideways by a whole
            //    column: one column height in entries, clamped to the ends so the
            //    first column's Left lands on the top-left and the last column's
            //    Right lands on the very bottom) --
            KeyCode::Left if self.lynx_motion() => self.lynx_up().await,
            KeyCode::Right if self.lynx_motion() => self.lynx_down().await,
            KeyCode::Left => {
                let empty = self.cmd.is_empty();
                let p = &mut self.panels[self.active];
                if empty && p.format == ViewFormat::Thumbs {
                    p.move_cursor(-1);
                } else if empty && p.brief_grid() {
                    let step = p.brief_rows.max(1) as isize;
                    p.move_cursor(-step);
                } else if cmdline {
                    self.cmd.move_left();
                }
            }
            KeyCode::Right => {
                let empty = self.cmd.is_empty();
                let p = &mut self.panels[self.active];
                if empty && p.format == ViewFormat::Thumbs {
                    p.move_cursor(1);
                } else if empty && p.brief_grid() {
                    let step = p.brief_rows.max(1) as isize;
                    p.move_cursor(step);
                } else if cmdline {
                    self.cmd.move_right();
                }
            }
            // In the 3D view Backspace walks up a level — and, like Enter, it
            // walks the *other* panel, since that is the one the view describes.
            // Only with an empty command line, so it still deletes a character
            // when there is one to delete.
            KeyCode::Backspace if self.panels[self.active].is_space3d() && self.cmd.is_empty() => {
                self.space3d_up().await;
            }
            KeyCode::Backspace if cmdline => self.cmd.backspace(),
            KeyCode::Delete if cmdline => self.cmd.delete(),
            KeyCode::Esc if cmdline => self.cmd.clear(),

            // -- View / sort / layout toggles (Ctrl chords) --
            KeyCode::Char('u') if ctrl => self.panels.swap(0, 1),
            KeyCode::Char('o') if ctrl => {
                // A nested instance (started inside another's subshell) can't run
                // its own subshell; explain rather than toggle.
                if self.subshell_disabled {
                    let title = crate::l10n::trd("Subshell disabled");
                    let msg = crate::l10n::trd(
                        "This Rat Commander is running inside another instance's subshell.",
                    );
                    self.show_info(&title, msg);
                } else {
                    return Flow::SubShell;
                }
            }
            KeyCode::Char('r') if ctrl => {
                let _ = self.active_panel().refresh().await;
            }
            KeyCode::Char('t') if ctrl => self.active_panel().toggle_mark_and_advance(),
            KeyCode::Char('x') if ctrl => self.split = self.split.toggle(),
            // Ctrl-P opens the fuzzy command palette (`!alt` so AltGr still types).
            KeyCode::Char('p') if ctrl && !alt => self.open_command_palette(),
            // Command-line history: Alt-P/Alt-N cycle previous/next in place;
            // Alt-Shift-H opens the scrollable Shell History window above it.
            // (`!ctrl` so AltGr = Ctrl+Alt still composes characters instead.)
            KeyCode::Char('p') if alt && !ctrl && cmdline => self.cmd.history_prev(),
            KeyCode::Char('n') if alt && !ctrl && cmdline => self.cmd.history_next(),
            // The two history windows share the letter: Alt-H lists the panel's
            // directories, Alt-Shift-H the shell's commands.
            KeyCode::Char('h') if alt && !ctrl => self.open_dir_history(),
            KeyCode::Char('H') if alt && !ctrl && cmdline => self.open_shell_history(),
            // Directory history (Midnight Commander keys): Alt-y back, Alt-u fwd.
            KeyCode::Char('y') if alt && !ctrl => self.go_back(self.active).await,
            KeyCode::Char('u') if alt && !ctrl => self.go_forward(self.active).await,
            // Directory hotlist (bookmarks), MC's Ctrl-\.
            KeyCode::Char('\\') if ctrl => self.open_hotlist(),
            // Alt-I points the other panel here; Alt-Shift-I sets this panel's
            // persistent listing filter (which used to hold the plain Alt-I).
            KeyCode::Char('i') if alt && !ctrl => self.sync_other_panel().await,
            KeyCode::Char('I') if alt && !ctrl => self.open_panel_filter(),
            // Alt-. shows / hides dotfiles (Midnight Commander's key for it).
            KeyCode::Char('.') if alt && !ctrl => self.toggle_dotfiles(self.active).await,
            // Alt-O shows the cursor's directory on the other panel and steps on.
            KeyCode::Char('o') if alt && !ctrl => self.chdir_other_panel().await,
            // Alt-T cycles the listing type (full / brief / details / tree / 3D).
            KeyCode::Char('t') if alt && !ctrl => {
                let side = self.active;
                // Skip any format this panel can't show — otherwise the cycle
                // would stick on a remote panel, which has no 3D view.
                let mut next = self.panels[side].format.toggle();
                for _ in 0..4 {
                    if next != ViewFormat::Space3d
                        || crate::space3d::is_crawlable(&self.panels[side].cwd)
                    {
                        break;
                    }
                    next = next.toggle();
                }
                self.set_format(side, next).await;
            }
            // Git: Ctrl-G stages/unstages, Alt-G opens the Git menu, and Alt-D
            // diffs the file against HEAD (the diff moved off Alt-G when the menu
            // took it; Ctrl-D can't be used — readline claims it to delete a
            // character on the command line, see `cmdline_edit_wanted`).
            // -- Directory tabs --
            // Ctrl-T (mc's "tag file") and Ctrl-W (readline kill-word) are both
            // taken, and Alt-1..9 are the Esc-N function-key aliases, so tabs
            // use these instead. Alt-J's picker matters: Ctrl-Tab is only
            // reported by terminals that send modified keys, so without a
            // pickable list, switching would silently not work for many users.
            KeyCode::Char('n') if ctrl && !alt => self.tab_new(self.active).await,
            KeyCode::Char('k') if alt && !ctrl => {
                let side = self.active;
                let idx = self.panels[side].tab;
                self.tab_close(side, idx).await;
            }
            KeyCode::Char('j') if alt && !ctrl => self.open_tab_picker(),
            KeyCode::Char('g') if ctrl && !alt => self.git_stage_toggle().await,
            KeyCode::Char('g') if alt && !ctrl => self.open_git_menu(),
            KeyCode::Char('d') if alt && !ctrl => self.open_git_diff().await,
            KeyCode::Char('e') if ctrl => {
                let p = self.active_panel();
                p.sort.reverse = !p.sort.reverse;
                p.resort();
            }

            // -- Selection by wildcard (only when the command line is empty) --
            KeyCode::Char('+') if self.cmd.is_empty() => self.open_select_group(true),
            KeyCode::Char('-') if self.cmd.is_empty() => self.open_select_group(false),
            KeyCode::Char('*') if self.cmd.is_empty() => self.invert_selection(),

            // -- Otherwise, type into the command line -- or, when it's hidden,
            //    start a quick search on the character (Midnight Commander does
            //    the same once its Layout → "Command prompt" is off). A lone
            //    Ctrl or Alt with a letter is an (unbound) shortcut, not text,
            //    so it isn't consumed; plain keys and AltGr combos (Ctrl+Alt,
            //    for composed characters) still type normally. --
            KeyCode::Char(c) if ctrl == alt => {
                if cmdline {
                    self.cmd.insert(c);
                } else if !c.is_control() {
                    self.start_quick_search_with(c);
                }
            }

            _ => {}
        }
        Flow::Continue
    }

    /// Alt-Enter: copy the name under the cursor onto the command line (shell-
    /// quoted when needed). In Tree view the highlighted directory's name is
    /// used; `..` is never copied.
    fn insert_name_under_cursor(&mut self) {
        let p = &self.panels[self.active];
        let name = if p.is_tree() {
            p.tree.as_ref().and_then(|t| t.selected_path()).map(|path| path.file_name())
        } else {
            p.current_entry().filter(|e| e.name != "..").map(|e| e.name.clone())
        };
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            self.cmd.insert_arg(&shell_arg(&name));
        }
    }

    /// Ctrl-H: open the Shell History window over the command line (a no-op when
    /// nothing has been run yet).
    fn open_shell_history(&mut self) {
        let dlg = ShellHistoryDialog::new(&self.cmd.history);
        if !dlg.is_empty() {
            self.dialog = Some(Dialog::ShellHistory(dlg));
        }
    }

    /// Toggle half-height panels (Ctrl-F4): the panels shrink to the top half of
    /// the body, exposing the console beneath them.
    fn toggle_half_height(&mut self) {
        self.half_height = !self.half_height;
    }

    /// Toggle the visibility of panel `side` (Ctrl-F1 / Ctrl-F2). When the panel
    /// being hidden currently has focus and the other panel is still visible,
    /// focus moves to that visible panel so the active panel is always one the
    /// user can see. Hiding both is allowed (the command line stays usable).
    fn toggle_panel_hidden(&mut self, side: usize) {
        self.panel_hidden[side] = !self.panel_hidden[side];
        let other = self.other_index();
        if self.panel_hidden[self.active] && !self.panel_hidden[other] {
            self.active = other;
        }
    }

    /// Show or hide the command line (the Settings form's "Command prompt" box,
    /// the command palette and Ctrl-F5 all land here). Hiding it clears any
    /// half-typed line, so the "is the line empty?" branches above can't behave
    /// differently from what's on screen, and gives the row back to the panels.
    /// Saving the config is left to the caller.
    pub(in crate::app::state) fn set_command_prompt(&mut self, on: bool) {
        self.config.command_prompt = on;
        if !on {
            self.cmd.clear();
        }
    }

    /// Ctrl-F5: flip the command line's visibility and remember the choice.
    fn toggle_command_prompt(&mut self) {
        self.set_command_prompt(!self.config.command_prompt);
        self.save_config_reporting();
    }

    /// Begin a quick search with an empty query (Alt-S / Ctrl-S). The cursor
    /// doesn't move until the first letter is typed (see `jump_quick_search`).
    fn start_quick_search_empty(&mut self) {
        self.quick_search = Some(QuickSearch { query: String::new() });
    }

    /// Begin a quick search already seeded with `c` — typing a printable
    /// character in the panel when the command line is hidden.
    fn start_quick_search_with(&mut self, c: char) {
        self.quick_search = Some(QuickSearch { query: c.to_string() });
        self.jump_quick_search();
    }

    /// Move the active panel's cursor to the first entry (in display order)
    /// whose name starts with the current quick-search query, case-insensitively.
    /// In Tree view the tree rows' labels are matched instead. No move when the
    /// query is empty or no entry matches (the cursor stays where it was).
    fn jump_quick_search(&mut self) {
        let q = match &self.quick_search {
            Some(qs) if !qs.query.is_empty() => qs.query.to_lowercase(),
            _ => return,
        };
        let panel = &mut self.panels[self.active];
        if panel.is_tree() {
            if let Some(tree) = panel.tree.as_mut()
                && let Some(idx) =
                    tree.rows.iter().position(|n| n.label.to_lowercase().starts_with(&q))
            {
                tree.cursor = idx;
            }
        } else if let Some(idx) =
            panel.entries.iter().position(|e| e.name.to_lowercase().starts_with(&q))
        {
            panel.cursor = idx;
        }
    }

    /// Handle a key while a quick search is active. Printable chars extend the
    /// query and re-jump; Backspace trims it (keeping the box open even when it
    /// empties); Esc or a navigation key closes it; Enter commits and falls
    /// through to the normal open-dir action; any other key exits the search and
    /// is re-dispatched as a normal panel key.
    async fn handle_quick_search_key(&mut self, key: KeyEvent) -> Flow {
        match key.code {
            // A modifier pressed on its own (Shift to reach an uppercase letter,
            // Ctrl, Alt) is reported as its own key under the enhanced keyboard
            // protocol — it must not dismiss the search.
            KeyCode::Modifier(_) => {}
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(qs) = self.quick_search.as_mut() {
                    qs.query.push(c);
                }
                self.jump_quick_search();
            }
            // Backspace trims the query but keeps the (possibly empty) box open;
            // only Esc or a navigation key dismisses it.
            KeyCode::Backspace => {
                if let Some(qs) = self.quick_search.as_mut() {
                    qs.query.pop();
                }
                self.jump_quick_search();
            }
            KeyCode::Esc => {
                self.quick_search = None;
            }
            KeyCode::Enter => {
                self.quick_search = None;
                // Boxed to break the async mutual recursion with handle_panel_key.
                return Box::pin(
                    self.handle_panel_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                )
                .await;
            }
            _ => {
                self.quick_search = None;
                return Box::pin(self.handle_panel_key(key)).await;
            }
        }
        Flow::Continue
    }

    pub(in crate::app::state) async fn enter_dir(&mut self) -> Flow {
        let p = &self.panels[self.active];
        // Directory / ".." navigation first, then "enter archive file".
        let target = p
            .target_dir_under_cursor()
            .or_else(|| archive_target_under_cursor(p))
            .or_else(|| native_target_under_cursor(p));
        let Some((newcwd, focus)) = target else {
            // Not a directory/native archive: an rc.ext `Open` rule may mount it
            // via an extfs script or run a command; else an image opens the
            // flasher (Linux), an executable is run, anything else with its
            // default app.
            if let Some(flow) = self.try_ext_open().await {
                return flow;
            }
            #[cfg(target_os = "linux")]
            if self.try_flash_under_cursor() {
                return Flow::Continue;
            }
            return self.open_or_execute_under_cursor().await;
        };
        self.navigate_active(newcwd, focus).await;
        Flow::Continue
    }

    /// Move the active panel to `newcwd`, focusing `focus` there — the
    /// navigation half of Enter, shared by the lynx-like arrows.
    pub(in crate::app::state) async fn navigate_active(
        &mut self,
        newcwd: VfsPath,
        focus: Option<String>,
    ) {
        // Re-resolve the backend: navigation may cross backends (local↔archive).
        let backend = match self.registry.resolve(&newcwd) {
            Ok(b) => b,
            Err(e) => {
                self.show_error(format!("Cannot open location: {e}"));
                return;
            }
        };
        // Atomic move: if the target can't be listed (e.g. permission denied),
        // the panel stays where it is rather than getting stuck in it.
        self.active_panel().try_enter(newcwd, backend, focus.as_deref()).await;
    }

    /// Whether Left/Right move through the directory tree in the active panel
    /// (the lynx-like motion setting): only with the command line empty, and
    /// only in a single-column listing — the multi-column Brief view and the
    /// Thumbnails grid keep the arrows for moving sideways, as Midnight
    /// Commander does, and the other views have no listing to walk.
    fn lynx_motion(&self) -> bool {
        let p = &self.panels[self.active];
        self.config.lynx_navigation
            && self.cmd.is_empty()
            && matches!(p.format, ViewFormat::Full | ViewFormat::Brief)
            && !p.brief_grid()
    }

    /// Lynx-like Left: go up to the parent directory, as Enter on `..` does —
    /// out of an archive's root or a find-file result list too.
    async fn lynx_up(&mut self) {
        if let Some((newcwd, focus)) = self.panels[self.active].parent_target() {
            self.navigate_active(newcwd, focus).await;
        }
    }

    /// Lynx-like Right: enter the directory under the cursor, or an archive
    /// (or other file the panel browses as a directory). Unlike Enter it never
    /// opens or runs a file, so it does nothing on one.
    async fn lynx_down(&mut self) {
        let p = &self.panels[self.active];
        let Some(e) = p.current_entry() else { return };
        let target = if !e.is_dir_like() && e.name != ".." {
            if p.is_panelized() {
                None
            } else {
                archive_target_under_cursor(p).or_else(|| native_target_under_cursor(p))
            }
        } else if let Some(paths) = p.result_paths.as_ref().filter(|_| e.name != "..") {
            // In find-file results Enter shows a directory in its parent; the
            // arrow goes into it.
            paths.get(p.cursor).map(|path| (path.clone(), None))
        } else {
            p.target_dir_under_cursor()
        };
        if let Some((newcwd, focus)) = target {
            self.navigate_active(newcwd, focus).await;
        }
    }

    /// Switch panel `side` to `fmt`, building or dropping its directory tree as
    /// Tree view is entered or left.
    pub(in crate::app::state) async fn set_format(&mut self, side: usize, fmt: ViewFormat) {
        // The 3D view's sizes come from walking the real filesystem, so it has
        // nothing to show for an archive, FTP or SFTP panel.
        if fmt == ViewFormat::Space3d && !crate::space3d::is_crawlable(&self.panels[side].cwd) {
            self.show_error(crate::l10n::tr("3D view needs a local directory"));
            return;
        }
        self.panels[side].format = fmt;
        if fmt == ViewFormat::Tree {
            self.panels[side].build_tree().await;
        } else {
            self.panels[side].tree = None;
        }
        if fmt == ViewFormat::Space3d {
            self.panels[side].build_space3d(self.config.space3d_style);
        } else {
            self.panels[side].space3d = None;
            self.panels[side].scene_area = None;
        }
    }

    /// The time machine's keys, live only while the active panel is in 3D view.
    ///
    /// `t` toggles it; `[`/`]` step one commit and `{`/`}` ten; `Shift-Home` and
    /// `Shift-End` jump to the ends. All of these are unclaimed elsewhere in the
    /// panel bindings, and none collides with the plain arrows the 3D view uses
    /// to move between boxes.
    pub(in crate::app::state) async fn timeline_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl || alt {
            return false;
        }
        let running = self.timeline.is_some();
        match key.code {
            KeyCode::Char('t') => {
                self.timeline_toggle().await;
                true
            }
            // Everything below only means anything while one is running, so the
            // keys stay free for quick search otherwise.
            KeyCode::Char('[') if running => {
                self.timeline_step(-1);
                true
            }
            KeyCode::Char(']') if running => {
                self.timeline_step(1);
                true
            }
            KeyCode::Char('{') if running => {
                self.timeline_step(-10);
                true
            }
            KeyCode::Char('}') if running => {
                self.timeline_step(10);
                true
            }
            KeyCode::Home if running && key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.timeline_end(false);
                true
            }
            KeyCode::End if running && key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.timeline_end(true);
                true
            }
            _ => false,
        }
    }

    /// Enter in the 3D view: point the *other* panel at the selected directory,
    /// mirroring what Enter does in Tree view. The 3D view describes that panel,
    /// so this also moves the focus and sends the camera flying to it.
    pub(in crate::app::state) async fn space3d_enter(&mut self) {
        let Some(path) = self.panels[self.active]
            .space3d
            .as_ref()
            .and_then(|sp| sp.selected_node().map(|n| n.path.clone()))
        else {
            return;
        };
        let other = self.other_index();
        let backend = self.registry.local();
        self.panels[other].try_enter(VfsPath::local(path), backend, None).await;
    }

    /// Backspace in the 3D view: walk the *other* panel up a level.
    pub(in crate::app::state) async fn space3d_up(&mut self) {
        let other = self.other_index();
        let Some(parent) = self.panels[other].cwd.path.parent().map(Path::to_path_buf) else {
            return;
        };
        let backend = self.registry.local();
        self.panels[other].try_enter(VfsPath::local(parent), backend, None).await;
    }

    /// Keys the 3D view handles itself. Returns true when one was consumed, so
    /// the normal panel bindings don't also act on it.
    pub(in crate::app::state) fn space3d_key(&mut self, key: KeyEvent) -> bool {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let Some(sp) = self.panels[self.active].space3d.as_mut() else {
            return false;
        };
        match key.code {
            // Alt-arrows orbit, leaving the plain arrows to move the selection.
            KeyCode::Left if alt => sp.orbit(-0.16, 0.0),
            KeyCode::Right if alt => sp.orbit(0.16, 0.0),
            KeyCode::Up if alt => sp.orbit(0.0, 0.10),
            KeyCode::Down if alt => sp.orbit(0.0, -0.10),
            KeyCode::Char('+') | KeyCode::Char('=') => sp.zoom(0.85),
            KeyCode::Char('-') | KeyCode::Char('_') => sp.zoom(1.18),
            KeyCode::Home => sp.reset_view(),
            // Plain arrows step between boxes on screen.
            KeyCode::Left => sp.step(-1.0, 0.0),
            KeyCode::Right => sp.step(1.0, 0.0),
            KeyCode::Up => sp.step(0.0, -1.0),
            KeyCode::Down => sp.step(0.0, 1.0),
            _ => return false,
        }
        true
    }

    /// Enter on a Tree-view row: open/close the branch under the cursor and point
    /// the *other* (inactive) panel at the selected directory.
    pub(in crate::app::state) async fn tree_enter(&mut self) {
        let Some(path) = self.active_panel().tree_toggle().await else {
            return;
        };
        let backend = match self.registry.resolve(&path) {
            Ok(b) => b,
            Err(e) => return self.show_error(format!("Cannot open location: {e}")),
        };
        let other = self.other_index();
        self.panels[other].try_enter(path, backend, None).await;
    }

    /// Handle a `cd` typed at the command line: change the active panel's
    /// directory. Supports `cd` / `cd ~` (home), `cd /abs`, `cd rel`, `cd ..`
    /// and `cd -` (back to the previous directory). Inside an archive an absolute
    /// path or `~` leaves for the local disk, and `..` at the archive's root steps
    /// out of it; on a remote session an absolute path stays on that host.
    pub(in crate::app::state) async fn change_dir(&mut self, arg: &str) {
        let arg = arg.trim();
        if arg == "-" {
            return self.go_back(self.active).await;
        }
        let cur = self.panels[self.active].cwd.clone();
        let home = arg.is_empty() || arg == "~" || arg.starts_with("~/");

        let newcwd: VfsPath = if cur.is_remote() {
            if home {
                return; // the remote home isn't known here
            }
            let base = if arg.starts_with('/') {
                VfsPath { scheme: cur.scheme.clone(), path: PathBuf::from("/"), container: None }
            } else {
                cur
            };
            walk_path(base, arg)
        } else if cur.is_plain_local()
            || home
            || Path::new(arg).is_absolute()
            || arg.starts_with('/')
        {
            let target: PathBuf = if arg.is_empty() || arg == "~" {
                home_dir()
            } else if let Some(rest) = arg.strip_prefix("~/") {
                home_dir().join(rest)
            } else {
                let raw = Path::new(arg);
                if raw.is_absolute() || !cur.is_plain_local() {
                    raw.to_path_buf()
                } else {
                    cur.path.join(raw)
                }
            };
            VfsPath::local(normalize_path(&target))
        } else {
            // Relative, inside an archive or extfs mount.
            walk_path(cur, arg)
        };

        let backend = match self.registry.resolve(&newcwd) {
            Ok(b) => b,
            Err(e) => return self.show_error(format!("Cannot open location: {e}")),
        };
        if !self.active_panel().try_enter(newcwd, backend, None).await {
            self.show_error(format!("cd: cannot change to {arg}"));
        }
    }

    fn open_menu(&mut self) {
        // F9 opens the pulldown menu matching the active panel: Left (0)/Right (4).
        let active = if self.active == 0 { 0 } else { 4 };
        self.menu = Some(
            MenuBarState::new(active, &self.session_list(), self.side_remote())
                .with_sort(self.panel_sorts())
                .with_dotfiles(self.panel_hide_dotfiles()),
        );
    }

    /// Each panel's `[left, right]` sort settings, ticked in the Sort order submenus.
    pub(in crate::app::state) fn panel_sorts(&self) -> [crate::panel::sort::SortConfig; 2] {
        [self.panels[0].sort, self.panels[1].sort]
    }

    /// Whether each panel hides its dotfiles, for ticking the panel menus.
    pub(in crate::app::state) fn panel_hide_dotfiles(&self) -> [bool; 2] {
        [self.panels[0].hide_dotfiles, self.panels[1].hide_dotfiles]
    }

    /// Show or hide panel `side`'s dotfiles and dot-directories (Alt-., or the
    /// panel menu), re-reading its listing — and its tree, in Tree view.
    pub(in crate::app::state) async fn toggle_dotfiles(&mut self, side: usize) {
        let p = &mut self.panels[side];
        p.hide_dotfiles = !p.hide_dotfiles;
        // A panelized result list is not a directory listing: leave it be, the
        // setting applies from the next reload.
        if !p.is_panelized() {
            let _ = p.refresh().await;
        }
        if p.is_tree() {
            p.build_tree().await;
        }
    }

    pub(in crate::app::state) fn open_user_menu(&mut self) {
        if self.user_menu.entries.is_empty() {
            return self.show_error("No user-menu entries (see the config 'menu' file)");
        }
        let ctx = self.build_menu_context();
        let sp = self.user_menu.shell_patterns;
        // Keep entries whose `+` inclusion condition passes (or that have none).
        let shown: Vec<_> = self
            .user_menu
            .entries
            .iter()
            .filter(|e| {
                e.include.as_deref().is_none_or(|c| crate::usermenu::eval_condition(c, &ctx, sp))
            })
            .cloned()
            .collect();
        if shown.is_empty() {
            return self.show_error("No user-menu entries apply here (see the 'menu' file)");
        }
        // Default entry = the first shown entry whose `=` condition passes.
        let default = shown
            .iter()
            .position(|e| {
                e.default.as_deref().is_some_and(|c| crate::usermenu::eval_condition(c, &ctx, sp))
            })
            .unwrap_or(0);
        self.dialog = Some(Dialog::UserMenu(UserMenuDialog::with_cursor(shown, default)));
    }

    /// Assemble the file/panel facts an mc menu condition (`f`/`t`/`x`/…) can
    /// inspect, from the active and other panels.
    fn build_menu_context(&self) -> crate::usermenu::MenuContext {
        use crate::vfs::VfsKind;
        let file_cond = |p: &crate::panel::Panel| {
            p.current_entry().map(|e| crate::usermenu::FileCond {
                name: e.name.clone(),
                is_regular: e.kind == VfsKind::File,
                is_dir: e.kind == VfsKind::Dir,
                is_link: e.kind == VfsKind::Symlink,
                is_exec: e.is_executable(),
                is_char: e.is_char_device(),
                is_block: e.is_block_device(),
                is_fifo: e.is_fifo(),
                is_socket: e.is_socket(),
            })
        };
        let active = &self.panels[self.active];
        let other = &self.panels[self.other_index()];
        crate::usermenu::MenuContext {
            file: file_cond(active),
            other_file: file_cond(other),
            dir: active.cwd.path.to_string_lossy().into_owned(),
            other_dir: other.cwd.path.to_string_lossy().into_owned(),
            tagged: !active.selection.is_empty(),
            other_tagged: !other.selection.is_empty(),
        }
    }

    /// Expand mc-style menu macros against the active panel.
    pub(in crate::app::state) fn expand_macros(&self, tpl: &str) -> String {
        self.expand_macros_with(tpl, &[])
    }

    /// Expand a user-menu command template against the panels. `answers` supplies
    /// the `%{…}` interactive-prompt substitutions in order (collected via
    /// [`menu_prompts`]); a `%{…}` with no matching answer is dropped.
    ///
    /// Mc-compatible macros: `%f`/`%p` current file, `%d` current dir, `%s`
    /// tagged-or-current, `%t` tagged files; the uppercase `%F`/`%P`/`%D`/`%S`/`%T`
    /// read the other panel; `%u` is the tagged list (the caller untags afterwards
    /// — see [`menu_uses_untag`]); `%x` is the extension. Value macros are
    /// shell-quoted by default; `%0X` turns quoting off, `%1X` forces it.
    /// `%view{…}` is stripped. `%%` is a literal percent.
    pub(in crate::app::state) fn expand_macros_with(
        &self,
        tpl: &str,
        answers: &[String],
    ) -> String {
        let quote = crate::vfs::remote::shell_quote;

        struct Vals {
            file: String,
            dir: String,
            ext: String,
            tagged: Vec<String>,
        }
        let vals = |p: &crate::panel::Panel| Vals {
            file: p.current_entry().map(|e| e.name.clone()).unwrap_or_default(),
            dir: p.cwd.path.to_string_lossy().into_owned(),
            ext: p.current_entry().map(|e| e.extension().to_string()).unwrap_or_default(),
            tagged: p.selection.marked_names(&p.entries).iter().map(|s| s.to_string()).collect(),
        };
        let a = vals(&self.panels[self.active]);
        let b = vals(&self.panels[self.other_index()]);

        // Emit a value / a tagged list, honoring the default and any %<digit> override.
        let emit = |out: &mut String, value: &str, default_quote: bool, qo: Option<bool>| {
            if qo.unwrap_or(default_quote) {
                out.push_str(&quote(value));
            } else {
                out.push_str(value);
            }
        };
        let emit_list = |out: &mut String, list: &[String], qo: Option<bool>| {
            let q = qo.unwrap_or(true);
            let parts: Vec<String> =
                list.iter().map(|n| if q { quote(n) } else { n.clone() }).collect();
            out.push_str(&parts.join(" "));
        };

        let mut answers = answers.iter();
        let mut out = String::with_capacity(tpl.len());
        let mut rest = tpl;
        while let Some(pos) = rest.find('%') {
            out.push_str(&rest[..pos]);
            rest = &rest[pos + 1..];

            // Optional %<digit> quoting override, only when it prefixes a value macro.
            let mut qo: Option<bool> = None;
            let mut cs = rest.chars();
            if let Some(d) = cs.next().and_then(|c| c.to_digit(10))
                && cs.next().is_some_and(|l| "fpdstuxFPDST".contains(l))
            {
                qo = Some(d != 0);
                rest = &rest[1..];
            }

            // %view / %view{kw,…}: strip the directive, emit nothing.
            if let Some(after) = rest.strip_prefix("view") {
                rest = after;
                if let Some(brace) = rest.strip_prefix('{') {
                    rest = brace.find('}').map_or("", |end| &brace[end + 1..]);
                }
                continue;
            }

            let mut mc = rest.chars();
            let letter = mc.next();
            rest = mc.as_str();
            match letter {
                Some('%') => out.push('%'),
                Some('{') => {
                    // Interactive prompt: substitute the next answer, drop `label}`.
                    match rest.find('}') {
                        Some(end) => {
                            if let Some(ans) = answers.next() {
                                out.push_str(ans);
                            }
                            rest = &rest[end + 1..];
                        }
                        None => rest = "",
                    }
                }
                Some('f') | Some('p') => emit(&mut out, &a.file, true, qo),
                Some('F') | Some('P') => emit(&mut out, &b.file, true, qo),
                Some('d') => emit(&mut out, &a.dir, true, qo),
                Some('D') => emit(&mut out, &b.dir, true, qo),
                Some('x') => emit(&mut out, &a.ext, false, qo),
                Some('t') | Some('u') => emit_list(&mut out, &a.tagged, qo),
                Some('T') => emit_list(&mut out, &b.tagged, qo),
                Some('s') => {
                    if a.tagged.is_empty() {
                        emit(&mut out, &a.file, true, qo);
                    } else {
                        emit_list(&mut out, &a.tagged, qo);
                    }
                }
                Some('S') => {
                    if b.tagged.is_empty() {
                        emit(&mut out, &b.file, true, qo);
                    } else {
                        emit_list(&mut out, &b.tagged, qo);
                    }
                }
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        }
        out.push_str(rest);
        out
    }

    /// F1: show the help screen — the embedded user manual. The `.md` name makes
    /// the viewer open in Markdown render mode (markup hidden); F8 toggles to the
    /// raw source, so enable syntax highlighting for that.
    pub(in crate::app::state) fn open_help(&mut self) {
        let mut v = ViewerState::new(HELP_NAME.to_string(), HELP_TEXT.as_bytes().to_vec());
        v.enable_syntax(self.dark_ui());
        // Land on the manual's outline so the reader can jump straight to a topic.
        v.open_outline();
        self.viewer = Some(v);
    }
}

/// Whether `key` should be handled as Emacs/readline editing of the command line
/// right now. The three keys that double as panel shortcuts (C-E reverse sort,
/// C-W cycle view, Alt-F File menu) only edit when the line is non-empty; when
/// empty they fall through to their panel meaning. Plain characters, Backspace,
/// Delete and the arrows are left to the main match (which has its own
/// empty-line special cases), so they are deliberately excluded here.
/// Whether the command line's readline editor claims `key` before the panel
/// shortcuts get a look in. Any panel binding must avoid these chords, or it
/// would be dead code (see the `git_shortcuts_are_not_swallowed` test).
pub(in crate::app::state) fn cmdline_edit_wanted(key: KeyEvent, empty: bool) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        // Always-editing Ctrl chords: begin/end, char left/right, delete char,
        // kill-to-end, yank, set-mark.
        KeyCode::Char('a' | 'b' | 'f' | 'd' | 'k' | 'y' | '@' | ' ') if ctrl && !alt => true,
        // C-H (delete prev char) and Alt-C-H (delete word back).
        KeyCode::Char('h') if ctrl => true,
        // Alt word motions / copy region.
        KeyCode::Char('b' | 'w') if alt && !ctrl => true,
        KeyCode::Backspace if alt => true,
        // Ctrl-W (kill word back) is unconditional now that the listing-type
        // toggle it used to share has moved to Alt-T.
        KeyCode::Char('w') if ctrl && !alt => true,
        // Panel-shortcut conflicts: edit only with text present.
        KeyCode::Char('e') if ctrl && !alt => !empty,
        KeyCode::Char('f') if alt && !ctrl => !empty,
        _ => false,
    }
}

/// Quote a filename for the command line only when it contains characters the
/// shell would treat specially; plain names are inserted verbatim so the common
/// case (`report.txt`) stays clean.
fn shell_arg(name: &str) -> String {
    let safe =
        !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || "._-+,:@%=/~".contains(c));
    if safe { name.to_string() } else { crate::vfs::remote::shell_quote(name) }
}

/// The labels of every `%{…}` interactive prompt in a user-menu command `tpl`,
/// in the order they appear (`%%` escapes a literal percent, so `%%{x}` is not a
/// prompt). The app pops one input dialog per label, then substitutes the typed
/// answers back into the template.
pub(in crate::app::state) fn menu_prompts(tpl: &str) -> Vec<String> {
    let mut labels = Vec::new();
    let mut chars = tpl.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        match chars.next() {
            Some('%') => {} // an escaped percent is not a prompt
            Some('{') => {
                let mut label = String::new();
                for lc in chars.by_ref() {
                    if lc == '}' {
                        break;
                    }
                    label.push(lc);
                }
                labels.push(label);
            }
            _ => {}
        }
    }
    labels
}

/// Whether `tpl` uses the `%u` macro (the tagged files, which mc untags on
/// return), so the caller can clear the selection once the command is queued.
pub(in crate::app::state) fn menu_uses_untag(tpl: &str) -> bool {
    let mut chars = tpl.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('%') => {} // an escaped percent is not a macro
                Some('u') => return true,
                _ => {}
            }
        }
    }
    false
}
