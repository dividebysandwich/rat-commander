//! UI rendering: the root `draw` plus the chrome widgets.

pub mod cmdline;
pub mod dialog;
pub mod fkeys;
pub mod gradient;
pub mod graphics;
pub mod hexcolor;
pub mod layout;
pub mod menu;
pub mod menubar;
pub mod pulldown;
pub mod textedit;
pub mod theme;
pub mod theme_editor;
pub mod trim;

use crate::app::state::AppState;
use crate::panel::render::render_panel;
use layout::SplitDir;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};

/// Render the entire UI for one frame, then paint the theme's per-element
/// gradients over the finished picture (see [`gradient`]).
pub fn draw(f: &mut Frame, state: &mut AppState) {
    // The screensaver covers everything: no panels, dialogs, pictures or
    // gradients underneath it.
    if let Some(saver) = state.saver.as_mut() {
        let area = f.area();
        state.last_area = area;
        saver.render(f.buffer_mut(), area);
        return;
    }
    gradient::reset();
    draw_body(f, state);
    // The theme editor draws its preview with the theme *being edited* and
    // paints that pane itself; the app theme's gradients would fight with it.
    if state.theme_editor.is_none() {
        let area = f.area();
        gradient::apply(f, area, &frame_theme(state));
    }
}

/// The active theme with this frame's animation state folded in.
fn frame_theme(state: &AppState) -> crate::ui::theme::Theme {
    let mut theme = state.theme.clone();
    theme.anim = state.anim_phase;
    theme.animated = state.config.animation && state.truecolor;
    theme
}

fn draw_body(f: &mut Frame, state: &mut AppState) {
    let theme = frame_theme(state);
    let area = f.area();
    // Remember the frame area so mouse clicks can be hit-tested next event.
    state.last_area = area;

    // The editor and viewer take over the entire screen — no menu bar, so the
    // file content uses the full height.
    if let Some(ed) = state.editor.as_mut() {
        let caret = crate::editor::render::draw(f, area, ed, &theme);
        // A dialog over the editor shows its own caret, or none: the editor's
        // would otherwise blink on through it (the frame cannot unset one).
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        } else if let Some(p) = caret {
            f.set_cursor_position(p);
        }
        return;
    }
    if let Some(v) = state.viewer.as_mut() {
        // A fullscreen pixel image would repaint over a modal dialog, so hand the
        // viewer graphics only when no dialog is up (it then falls back to
        // half-block art, which composites with the dialog correctly).
        let view_gfx = if state.dialog.is_some() { None } else { state.gfx.as_mut() };
        crate::viewer::render::render(f, area, v, &theme, view_gfx);
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }
    if let Some(pv) = state.procview.as_mut() {
        // The process explorer's graphs animate whenever truecolor is available,
        // regardless of the global animation toggle.
        let mut th = theme.clone();
        th.animated = state.truecolor;
        crate::proc::render::render(f, area, pv, &th, state.gfx.as_mut());
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }
    if let Some(dv) = state.diskview.as_mut() {
        crate::disk::render::render(f, area, dv, &theme, state.gfx.as_mut());
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }
    if let Some(dv) = state.diffview.as_mut() {
        crate::diff::render::render(f, area, dv, &theme);
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }
    if let Some(hd) = state.hexdiff.as_mut() {
        crate::diff::hexrender::render(f, area, hd, &theme);
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }
    if let Some(te) = state.theme_editor.as_mut() {
        theme_editor::render::render(f, area, te, &theme);
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }
    if let Some(mv) = state.mountview.as_mut() {
        crate::mount::render::render(f, area, mv, &theme);
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }
    if let Some(nv) = state.netview.as_mut() {
        // The overview diagram auto-refreshes; its full-width terminal-graphics
        // image would repaint over a modal dialog on the next update (the diff
        // won't re-emit the dialog's unchanged cells). Render the net view without
        // graphics while a dialog is up so the dialog composites correctly.
        let net_gfx = if state.dialog.is_some() { None } else { state.gfx.as_mut() };
        crate::net::render::render(f, area, nv, &theme, net_gfx);
        if let Some(d) = &mut state.dialog {
            d.render(f, area, &theme, state.gfx.as_mut());
        }
        return;
    }

    // The command line can be switched off (Ctrl-F5 / Settings → "Command
    // prompt"), in which case its row collapses to nothing and the panels take
    // it over. The menu bar's row does the same when the bar isn't always shown.
    // The four rows are kept so the `rows[N]` indices don't shift.
    let cmd_h = u16::from(state.config.command_prompt);
    let bar_h = u16::from(state.config.menu_bar);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(bar_h), // menu bar (0 when hidden)
            Constraint::Min(1),        // panels
            Constraint::Length(cmd_h), // command line (0 when hidden)
            Constraint::Length(1),     // function keys
        ])
        .split(area);

    // Half-height mode confines the panels to the top half of the body; the
    // bottom half is left unpainted, exposing the backdrop (Norton-Commander
    // style). Ctrl-F1 / Ctrl-F2 hide the left / right panel entirely; a hidden
    // side yields its space so the visible panel fills the width (and both may
    // be hidden, leaving only the menu and F-key bars).
    let panels_area = if state.half_height {
        Rect { height: rows[1].height.div_ceil(2), ..rows[1] }
    } else {
        rows[1]
    };
    // Each panel keeps its usual half of the split; hiding one simply leaves its
    // half as exposed backdrop rather than growing the surviving panel.
    let (l, r) = split_body(panels_area, state.split);
    let left_area = (!state.panel_hidden[0]).then_some(l);
    let right_area = (!state.panel_hidden[1]).then_some(r);

    // Paint the command-line console across the whole body first; the panels are
    // drawn over it, so it only shows through where a panel is hidden or the
    // half-height mode exposes it (Norton-Commander style). Skipped until the
    // shell has produced output, so the backdrop stays blank until then. The
    // console is sized to the whole terminal (matching the PTY), so its recent
    // lines are anchored to the bottom of the body (see `render_console`).
    if state.console.is_used() {
        // The "scrolled back" mark goes where the backdrop shows: the lower half
        // in half-height mode, else a hidden panel's half.
        let shown = if state.half_height {
            let top = panels_area.height;
            Rect { y: rows[1].y + top, height: rows[1].height - top, ..rows[1] }
        } else if state.panel_hidden[0] && !state.panel_hidden[1] {
            l
        } else if state.panel_hidden[1] && !state.panel_hidden[0] {
            r
        } else {
            rows[1]
        };
        render_console(f, rows[1], &state.console, shown);
    }

    let active = state.active;
    let brief_cols = state.config.brief_columns;
    // Nerd Font markers follow the settings form's checkbox while it is open, so
    // ticking it redraws the listings behind the dialog (as the theme does).
    let nerd = state.nerd_font_active();
    // The quick search renders as an inline input on the active panel's
    // mini-status row (FAR/NC style); only the active panel shows it.
    let left_qs =
        if active == 0 { state.quick_search.as_ref().map(|q| q.query.as_str()) } else { None };
    let right_qs =
        if active == 1 { state.quick_search.as_ref().map(|q| q.query.as_str()) } else { None };
    // Whether the terminal-graphics layer can draw a pixel-image preview.
    // Pixel images are suppressed while a dialog or the menu is up (a repainted
    // image would bleed over them), so the panels must be told that too — the 3D
    // view then draws its cell fallback in place instead of leaving a hole.
    let gfx_on = state.dialog.is_none()
        && state.menu.is_none()
        && state.gfx.as_ref().is_some_and(|g| g.available());
    for (i, area_opt, qs) in [(0, left_area, left_qs), (1, right_area, right_qs)] {
        if let Some(pa) = area_opt {
            render_panel(
                f,
                pa,
                &mut state.panels[i],
                active == i,
                &state.details[i],
                &theme,
                brief_cols,
                qs,
                gfx_on,
                nerd,
            );
        } else {
            // A hidden panel keeps no live geometry, so stray clicks in the
            // freed area can't move an unseen cursor or show a stray caret.
            state.panels[i].hit = None;
            state.panels[i].quick_caret = None;
            state.panels[i].preview_image_area = None;
            if let Some(av) = &state.details[i].audio {
                av.clear_hits();
            }
        }
    }

    // Composite any Details image-thumbnail previews with the graphics layer, now
    // that the panels are laid out. Skipped while a dialog or the menu is up, so a
    // repainted image can't bleed over them (as with the net-view diagram above).
    if state.dialog.is_none() && state.menu.is_none() {
        // The 3D view's raster. `panels` and `gfx` are disjoint fields, so both
        // can be borrowed at once; the panel renderer only recorded the target
        // rect, because it has no access to `Gfx` itself.
        let now = state.frame_at;
        let AppState { panels, gfx, .. } = &mut *state;
        for (i, panel) in panels.iter_mut().enumerate() {
            let (Some(area), Some(sp), Some(g)) =
                (panel.scene_area, panel.space3d.as_mut(), gfx.as_mut())
            else {
                continue;
            };
            let (pw, ph) = crate::space3d::render::raster_size(g.px_size(area));
            // Re-frame for the shape it is being drawn into, so a resized panel
            // refills rather than cropping or stranding the scene.
            sp.set_viewport(pw, ph);
            sp.bounds_px = (pw, ph);
            let boxes = sp.boxes(&crate::space3d::ScenePalette::from_theme(&theme));
            // Record where each box landed, in the same raster the image is
            // built in, so a click lands on what the user sees.
            sp.bounds = crate::space3d::raster3d::project_bounds(
                pw,
                ph,
                &boxes,
                sp.cam.eye(),
                sp.cam.target,
            );
            let slot = crate::ui::graphics::Slot::Space3d(i as u16);
            let fresh = crate::space3d::render::signature(sp, &boxes, pw, ph, &theme);
            // Ration the rebuilds. Re-encoding this raster and re-transmitting
            // it is megabytes down the terminal, and the view is drawn once per
            // keypress in the panel it describes — the scene highlights that
            // panel's cursor, so those keypresses really do change the picture.
            // Handing `draw_cached` the signature already on screen is what
            // makes it reuse the image instead of building a new one; the view
            // remembers it owes a paint and keeps asking for frames until it
            // has been given one.
            let sig = match g.cached_sig(slot) {
                // Nothing changed: already free, and nothing to ration.
                Some(shown) if shown == fresh => shown,
                // A rebuild too soon after the last one: keep what is up there.
                Some(shown) if !sp.claim_repaint(now) => shown,
                // Rebuilding — including the first paint, which nothing precedes
                // and which must therefore start the interval rather than skip it.
                _ => {
                    sp.mark_painted(now);
                    fresh
                }
            };
            g.draw_cached(f, area, slot, sig, || {
                crate::space3d::render::rasterize(sp, &boxes, pw, ph, &theme)
            });
        }
        // The thumbnail grid's pictures, one slot per cell on screen.
        for (side, panel) in state.panels.iter().enumerate() {
            let Some(g) = state.gfx.as_mut() else { break };
            for (cell, (rect, thumb)) in panel.thumb_cells.iter().enumerate() {
                let target = crate::util::img::center_rect(
                    *rect,
                    thumb.img.width(),
                    thumb.img.height(),
                    g.cell(),
                );
                let slot = crate::ui::graphics::Slot::Thumb(side as u8, cell as u16);
                g.draw_cached(f, target, slot, thumb.sig, || thumb.img.clone());
            }
        }
        for i in 0..2 {
            // An audio preview's spectrogram or waveform.
            if let Some(area) = state.panels[i].preview_image_area
                && let crate::details::Preview::Audio(_) = &state.details[i].preview
                && let Some(av) = &state.details[i].audio
                && let Some(g) = state.gfx.as_mut()
            {
                let slot = crate::ui::graphics::Slot::DetailsPreview(i as u16);
                crate::audio::widget::draw_pixels(g, f, area, av, &theme, slot);
            }
            if let Some(area) = state.panels[i].preview_image_area
                && let crate::details::Preview::Image(pi) = &state.details[i].preview
                && let Some(g) = state.gfx.as_mut()
            {
                // Centre the thumbnail in the preview area (aspect-preserved),
                // using the terminal's cell-pixel size to size the target rect.
                let target =
                    crate::util::img::center_rect(area, pi.img.width(), pi.img.height(), g.cell());
                let (sig, img) = (pi.sig, &pi.img);
                g.draw_cached(
                    f,
                    target,
                    crate::ui::graphics::Slot::DetailsPreview(i as u16),
                    sig,
                    || img.clone(),
                );
            }
        }
    }

    let caret = state.config.command_prompt.then(|| {
        let cwd = state.console_cwd().display();
        cmdline::render(f, rows[2], &state.cmd, &cwd, &theme)
    });

    fkeys::render(f, rows[3], &fkeys::panel_labels(), &theme);

    // After the panels: a bar that isn't always shown appears over their top row.
    render_menu_bar(f, Rect { height: 1, ..area }, state, &theme);

    // Pulldown menu overlays the panels (but sits below modal dialogs).
    if let Some(m) = &mut state.menu {
        m.render(f, area, &theme);
    }

    if let Some(d) = &mut state.dialog {
        // A drive/connection picker anchors over its target panel; if that panel
        // is hidden, fall back to centering on the whole screen.
        let darea = match d.anchor_panel() {
            Some(0) => left_area.unwrap_or(area),
            Some(1) => right_area.unwrap_or(area),
            _ => area,
        };
        d.render(f, darea, &theme, state.gfx.as_mut());
    } else if state.menu.is_none() {
        // A live quick search shows its caret on the active panel; otherwise
        // the command line is the editable focus. With the command line hidden
        // and no search running, nothing is editable, so the cursor is left
        // unset and the terminal hides it.
        if let Some(qp) = state.panels[active].quick_caret {
            f.set_cursor_position(qp);
        } else if let Some(caret) = caret {
            f.set_cursor_position(caret);
        }
    }
}

/// Draw the menu bar into the top row `bar`, if it is showing, and the widgets
/// that share the row with it.
fn render_menu_bar(f: &mut Frame, bar: Rect, state: &AppState, theme: &crate::ui::theme::Theme) {
    if state.menu_bar_shown() {
        // Accelerator letters show while the menu is open, or when Alt arms them
        // (only in classic menu mode — quick search uses Alt for its own input).
        menubar::render(f, bar, theme, state.menu.is_some() || state.alt_hint);

        // System-status widget on the right of the menu bar (wide screens only).
        if state.config.system_status && bar.width >= menubar::STATUS_MIN_WIDTH {
            let sw = menubar::STATUS_WIDTH;
            let status_area = Rect { x: bar.x + bar.width - sw, width: sw, ..bar };
            menubar::render_status(f, status_area, &state.sampler, theme);
        }
    }

    // Mini progress bar for backgrounded transfers, to the left of the status
    // widget (or right-anchored when it's hidden).
    if let Some((done, total, count)) = state.background_summary()
        && let Some(rect) = state.menu_progress_rect(bar)
    {
        menubar::render_mini_progress(f, rect, done, total, count, theme);
    }
}

/// Paint the console emulator's screen into `area`, cell for cell, as the
/// backdrop behind the panels. The console is sized to the whole terminal, so
/// its rows are anchored to the *bottom*: the cursor line (the live prompt)
/// lands on the last row of `area` and the rows above it fill upward, so the
/// most recent output sits just above the command line and stays visible even
/// when only the lower part of the backdrop is exposed (half-height mode).
/// Default colours map to `Color::Reset`, so it matches the real terminal.
/// `shown` is the part of `area` the panels leave exposed, where the mark for a
/// scrolled-back view is drawn.
fn render_console(f: &mut Frame, area: Rect, console: &crate::console::Console, shown: Rect) {
    use ratatui::style::{Modifier, Style};
    let parser = console.parser();
    let Ok(parser) = parser.lock() else { return };
    let screen = parser.screen();
    let (rows, cols) = screen.size();
    // Map emulator row -> body row so the cursor line lands on the bottom of the
    // body; rows above fill upward, rows off either end are clipped. Signed,
    // since the emulator (full terminal) is usually taller than the body.
    let offset = area.height as i32 - 1 - screen.cursor_position().0 as i32;
    let buf = f.buffer_mut();
    for r in 0..rows {
        let ty = r as i32 + offset;
        if ty < 0 || ty >= area.height as i32 {
            continue;
        }
        let ty = ty as u16;
        for c in 0..area.width.min(cols) {
            let Some(cell) = screen.cell(r, c) else { continue };
            let mut style =
                Style::default().fg(vt_color(cell.fgcolor())).bg(vt_color(cell.bgcolor()));
            if cell.bold() {
                style = style.add_modifier(Modifier::BOLD);
            }
            if cell.italic() {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if cell.underline() {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            if cell.inverse() {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let contents = cell.contents();
            let target = &mut buf[(area.x + c, area.y + ty)];
            target.set_symbol(if contents.is_empty() { " " } else { contents });
            target.set_style(style);
        }
    }
    // Scrolled back into history: say so, top right of the part of the backdrop
    // that shows (`shown`), as "↑N" lines from live.
    let back = screen.scrollback();
    if back > 0 && shown.height > 0 {
        let label = format!(" ↑{back} ");
        let w = label.chars().count() as u16;
        let x0 = shown.x + shown.width.saturating_sub(w);
        for (i, ch) in label.chars().enumerate() {
            let x = x0 + i as u16;
            if x >= shown.x + shown.width {
                break;
            }
            let target = &mut buf[(x, shown.y)];
            target.set_symbol(ch.encode_utf8(&mut [0; 4]));
            target.set_style(Style::default().add_modifier(Modifier::REVERSED));
        }
    }
}

/// Convert a `vt100` colour to a Ratatui one; the terminal default maps to
/// `Color::Reset` so console output keeps the real terminal's default colours.
fn vt_color(c: vt100::Color) -> ratatui::style::Color {
    use ratatui::style::Color;
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Split the body area into (first-panel, second-panel) according to `split`.
fn split_body(area: Rect, split: SplitDir) -> (Rect, Rect) {
    let dir = match split {
        SplitDir::Vertical => Direction::Horizontal,
        SplitDir::Horizontal => Direction::Vertical,
    };
    let parts = Layout::default()
        .direction(dir)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    (parts[0], parts[1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::state::AppState;
    use crate::util::async_bridge;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    fn buffer_text(buf: &Buffer) -> String {
        let mut s = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    #[tokio::test]
    async fn renders_chrome_and_columns() {
        let (tx, _rx) = async_bridge::channel();
        let mut state = AppState::new(tx);
        // Pin the Full format so the test is independent of any persisted view.
        state.panels[0].format = crate::panel::ViewFormat::Full;
        state.panels[1].format = crate::panel::ViewFormat::Full;
        state.init().await;

        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &mut state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());

        // Menu bar, panel header columns, and the function-key row.
        for needle in [
            "File",
            "Options",
            "Right", // menu bar
            "Name",
            "Size",
            "Modify time", // full-format header
            "Help",
            "Copy",
            "Delete",
            "Quit", // F-key row
        ] {
            assert!(text.contains(needle), "expected UI to contain {needle:?}");
        }
        // Vertical column separators are drawn.
        assert!(text.contains('│'), "expected vertical column separators");
    }

    #[tokio::test]
    async fn renders_menu_overlay() {
        let (tx, _rx) = async_bridge::channel();
        let mut state = AppState::new(tx);
        state.init().await;
        state.menu = Some(crate::ui::menu::MenuBarState::new(1, &[], [false, false]));

        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &mut state)).unwrap();
        let text = buffer_text(terminal.backend().buffer());

        for needle in ["View", "Chmod", "Symlink", "Quit"] {
            assert!(text.contains(needle), "menu should contain {needle:?}");
        }
    }

    #[test]
    fn viewer_renders_hex_dump() {
        use crate::viewer::{ViewMode, ViewerState};
        let mut v = ViewerState::new("f.bin".into(), b"AB".to_vec());
        v.mode = ViewMode::Hex;
        let theme = crate::ui::theme::Theme::mc();

        let backend = TestBackend::new(80, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| crate::viewer::render::render(f, f.area(), &mut v, &theme, None))
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());

        assert!(text.contains("41 42"), "hex bytes for 'AB'");
        assert!(text.contains("|AB|"), "ascii gutter");
    }

    #[test]
    fn editor_renders_status_and_text() {
        use crate::editor::EditorState;
        use crate::editor::render::render as ed_render;
        use crate::vfs::VfsPath;
        let mut ed = EditorState::new("note.txt".into(), VfsPath::local("/tmp/n"), "hello\nworld");
        let theme = crate::ui::theme::Theme::mc();

        let backend = TestBackend::new(80, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| ed_render(f, f.area(), &mut ed, &theme)).unwrap();
        let text = buffer_text(terminal.backend().buffer());

        assert!(text.contains("note.txt"), "status shows filename");
        assert!(text.contains("Ln 1/2"), "status shows line/total");
        assert!(text.contains("C=104") || text.contains("0x68"), "ASCII code of 'h'");
        assert!(text.contains("hello") && text.contains("world"), "text body");
        assert!(text.contains("Save") && text.contains("Quit"), "shortcut bar");
    }
}

#[cfg(test)]
mod feature_tests {
    use super::*;
    use crate::app::state::AppState;
    use crate::util::async_bridge;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// A key press with the Control modifier held (e.g. Ctrl-F1).
    fn key_ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn text_of(t: &Terminal<TestBackend>) -> String {
        let b = t.backend().buffer();
        let mut s = String::new();
        for y in 0..b.area.height {
            for x in 0..b.area.width {
                s.push_str(b[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    /// A rendered `AppState` at 120x30, driven through one `draw`.
    async fn drawn(state: &mut AppState) -> Terminal<TestBackend> {
        let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
        t.draw(|f| draw(f, state)).unwrap();
        t
    }

    /// A thumbnail grid on a graphics terminal hands each ready picture to the
    /// graphics layer, one slot per cell.
    #[tokio::test]
    async fn the_thumbnail_grid_composites_its_pictures_with_graphics() {
        let (tx, _rx) = crate::util::async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.gfx = Some(crate::ui::graphics::Gfx::test_halfblocks());
        st.panels[0].format = crate::panel::ViewFormat::Thumbs;
        let e = crate::vfs::VfsEntry {
            name: "shot.png".into(),
            kind: crate::vfs::VfsKind::File,
            size: 10,
            ..st.panels[0].entries.first().cloned().expect("a listing")
        };
        st.panels[0].entries = vec![e.clone()];
        st.panels[0].cursor = 0;
        let mut cache = crate::thumbs::ThumbCache::default();
        let bg = crate::ui::graphics::raster::rgb(st.theme.panel_bg);
        let key = crate::thumbs::ThumbKey::new(&st.panels[0].cwd, &e, cache.size, bg);
        cache.start(key.clone());
        let img = image::RgbaImage::from_pixel(32, 24, image::Rgba([1, 2, 3, 255]));
        cache.finish(key, Some(std::sync::Arc::new(crate::thumbs::Thumb { sig: 77, img })));
        st.panels[0].thumbs = Some(cache);
        drawn(&mut st).await;
        let g = st.gfx.as_ref().unwrap();
        assert_eq!(g.cached_sig(crate::ui::graphics::Slot::Thumb(0, 0)), Some(77));
    }

    /// The screensaver covers the whole screen: no panels, bars or dialogs.
    #[tokio::test]
    async fn the_screensaver_draws_over_everything() {
        let (tx, _rx) = crate::util::async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.config.screensaver = crate::config::SaverKind::Starfield;
        assert!(panel_count(&drawn(&mut st).await) > 0);
        st.dialog = Some(crate::ui::dialog::Dialog::Message(
            crate::ui::dialog::MessageDialog::error("still there underneath"),
        ));
        st.start_saver();
        let t = drawn(&mut st).await;
        let text = text_of(&t);
        assert_eq!(panel_count(&t), 0, "no panels");
        assert!(!text.contains("underneath") && !text.contains("Help"), "no dialog, no F-key bar");
        let buf = t.backend().buffer();
        assert!(
            buf.content().iter().all(|c| c.bg == crate::saver::BLACK),
            "all black behind the stars"
        );
    }

    /// Each rendered panel contributes exactly one top-left border corner, so
    /// counting them tells how many panels are on screen.
    fn panel_count(t: &Terminal<TestBackend>) -> usize {
        text_of(t).matches('┌').count()
    }

    /// The text of a single rendered row.
    fn row_text(b: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..b.area.width).map(|x| b[(x, y)].symbol()).collect()
    }

    /// How many rows the (side-by-side) panels span: the distance from their top
    /// border corner to their bottom one, inclusive.
    fn panel_height(b: &ratatui::buffer::Buffer) -> u16 {
        let row_has = |y: u16, ch: &str| (0..b.area.width).any(|x| b[(x, y)].symbol() == ch);
        let top = (0..b.area.height).find(|&y| row_has(y, "┌")).expect("a panel top border");
        let bottom = (0..b.area.height).rfind(|&y| row_has(y, "└")).expect("a panel bottom border");
        bottom - top + 1
    }

    /// With graphics available the 3D panel hands its area to the root layer,
    /// which builds and ships the raster — and only rebuilds it when something
    /// The 3D style is a setting, so it has to travel from the config all the
    /// way into the panel's own scene — and keep doing so when it changes, which
    /// is what makes the Settings dropdown preview live.
    #[tokio::test]
    async fn the_configured_3d_style_reaches_the_panel_and_follows_a_change() {
        use crate::config::Space3dStyle;
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.config.space3d_style = Space3dStyle::Fsn;
        st.panels[0].format = crate::panel::ViewFormat::Space3d;
        st.panels[0].build_space3d(st.config.space3d_style);
        assert_eq!(
            st.panels[0].space3d.as_ref().map(|s| s.style),
            Some(Space3dStyle::Fsn),
            "the very first frame is drawn in the configured style"
        );

        // Now change the setting under it, as the settings preview does.
        st.config.space3d_style = Space3dStyle::Cubes;
        st.update_space3d();
        assert_eq!(
            st.panels[0].space3d.as_ref().map(|s| s.style),
            Some(Space3dStyle::Cubes),
            "and a change is pushed in on the next loop iteration"
        );
    }

    /// the image depends on has actually changed.
    #[tokio::test]
    async fn the_root_layer_composites_the_3d_panel_and_caches_it() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.truecolor = true;
        st.gfx = Some(crate::ui::graphics::Gfx::test_halfblocks());
        st.panels[0].format = crate::panel::ViewFormat::Space3d;
        st.panels[0].build_space3d(st.config.space3d_style);

        let mut sp = st.panels[0].space3d.take().expect("3D state");
        // A small hand-made cache, animated to rest so the boxes are at their
        // final size and the camera is settled.
        let mut tree = crate::sizes::SizeTree::new();
        let root = sp.focus.clone();
        let r = tree.ensure(&root);
        tree.mark_listed(r);
        for (name, size) in [("alpha", 9_000_000u64), ("beta", 2_000_000)] {
            let p = root.join(name);
            let id = tree.ensure(&p);
            tree.mark_listed(id);
            tree.add_file(id, &p.join("f"), size);
        }
        sp.sync_from(&tree);
        let mut now = std::time::Instant::now();
        for _ in 0..500 {
            now += std::time::Duration::from_millis(33);
            sp.advance(now);
        }
        assert!(!sp.needs_frames(), "a settled camera stops asking for frames");
        st.panels[0].space3d = Some(sp);

        let _ = drawn(&mut st).await;
        assert!(st.panels[0].scene_area.is_some(), "the panel handed its area to the root layer");
        assert!(
            st.panels[0].space3d.as_ref().is_some_and(|s| !s.bounds.is_empty()),
            "and the projected box bounds were recorded for hit-testing"
        );

        // The signature must be stable across frames while nothing moves —
        // otherwise the raster would be rebuilt at the frame rate.
        let theme = frame_theme(&st);
        let sp = st.panels[0].space3d.as_ref().unwrap();
        let (pw, ph) = crate::space3d::render::raster_size(sp.bounds_px);
        let pal = crate::space3d::ScenePalette::from_theme(&theme);
        let sig = crate::space3d::render::signature(sp, &sp.boxes(&pal), pw, ph, &theme);
        let _ = drawn(&mut st).await;
        let sp = st.panels[0].space3d.as_ref().unwrap();
        assert_eq!(
            crate::space3d::render::signature(sp, &sp.boxes(&pal), pw, ph, &theme),
            sig,
            "a settled scene keeps the same signature, so the image is not rebuilt"
        );
    }

    /// The 3D view highlights the *other* panel's cursor, so an arrow key over
    /// there is a change of picture — and on a graphics terminal a change of
    /// picture means re-encoding the raster and re-transmitting the whole image,
    /// megabytes of it. Held-down keys deliver those far faster than a terminal
    /// can swallow them, so consecutive frames must reuse the image already up.
    #[tokio::test]
    async fn the_3d_image_is_rationed_rather_than_re_shipped_every_frame() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.truecolor = true;
        st.gfx = Some(crate::ui::graphics::Gfx::test_halfblocks());
        st.panels[0].format = crate::panel::ViewFormat::Space3d;
        st.panels[0].build_space3d(st.config.space3d_style);

        let mut sp = st.panels[0].space3d.take().expect("3D state");
        let mut tree = crate::sizes::SizeTree::new();
        let root = sp.focus.clone();
        let r = tree.ensure(&root);
        tree.mark_listed(r);
        for (name, size) in [("alpha", 9_000_000u64), ("beta", 2_000_000)] {
            let p = root.join(name);
            let id = tree.ensure(&p);
            tree.mark_listed(id);
            tree.add_file(id, &p.join("f"), size);
        }
        // A clock of its own, so settling the animation never touches the
        // wall-clock interval the rationing is measured against.
        let mut clock = std::time::Instant::now();
        let mut settle = |sp: &mut crate::space3d::Space3d| {
            for _ in 0..500 {
                clock += std::time::Duration::from_millis(33);
                sp.advance(clock);
            }
        };
        sp.sync_from(&tree);
        settle(&mut sp);
        st.panels[0].space3d = Some(sp);

        // `frame_at` is the render loop's job; here the test is the loop, which
        // is what keeps this independent of how long an unoptimized build takes
        // to draw.
        let t0 = std::time::Instant::now();
        let slot = crate::ui::graphics::Slot::Space3d(0);
        st.frame_at = t0;
        let _ = drawn(&mut st).await;
        let first = st.gfx.as_ref().unwrap().cached_sig(slot).expect("the scene was shipped once");

        // The other panel's cursor lands on a directory: the highlight moves, so
        // the picture is genuinely different from the one on screen.
        let mut sp = st.panels[0].space3d.take().unwrap();
        sp.set_cursor(Some(&root.join("alpha")));
        sp.sync_from(&tree);
        settle(&mut sp);
        assert!(!sp.needs_frames(), "the scene is settled again before the frame is drawn");
        st.panels[0].space3d = Some(sp);

        st.frame_at = t0 + std::time::Duration::from_millis(5);
        let _ = drawn(&mut st).await;
        assert_eq!(
            st.gfx.as_ref().unwrap().cached_sig(slot),
            Some(first),
            "a frame 5 ms after the last reuses the image already on screen"
        );
        assert!(
            st.panels[0].space3d.as_ref().is_some_and(|s| s.needs_frames()),
            "and the held-back paint asks for the frame that will deliver it"
        );

        // A frame a full interval on ships the new picture.
        st.frame_at = t0 + std::time::Duration::from_millis(40);
        let _ = drawn(&mut st).await;
        assert_ne!(
            st.gfx.as_ref().unwrap().cached_sig(slot),
            Some(first),
            "a frame a full interval later ships the moved highlight"
        );
        assert!(
            st.panels[0].space3d.as_ref().is_some_and(|s| !s.needs_frames()),
            "and the view stops asking for frames again"
        );
    }

    /// A dialog suppresses pixel images, so the 3D panel must draw its cell
    /// fallback in place rather than leaving a hole behind the dialog.
    #[tokio::test]
    async fn the_3d_panel_falls_back_to_cells_while_a_dialog_is_up() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.truecolor = true;
        st.gfx = Some(crate::ui::graphics::Gfx::test_halfblocks());
        st.panels[0].format = crate::panel::ViewFormat::Space3d;
        st.panels[0].build_space3d(st.config.space3d_style);

        let _ = drawn(&mut st).await;
        assert!(st.panels[0].scene_area.is_some(), "graphics path while nothing is up");

        st.dialog =
            Some(crate::ui::dialog::Dialog::Confirm(crate::ui::dialog::ConfirmDialog::quit()));
        let _ = drawn(&mut st).await;
        assert!(
            st.panels[0].scene_area.is_none(),
            "with a dialog up the panel draws itself instead of deferring"
        );
    }

    #[tokio::test]
    async fn a_gradient_theme_ramps_the_panels_and_the_bars() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.truecolor = true;
        st.theme = crate::ui::theme::Theme::by_name("Rat Commander Neon", true);

        let t = drawn(&mut st).await;
        let b = t.backend().buffer();
        let bg = |x: u16, y: u16| b[(x, y)].bg;

        // The panel background ramps down the body (a still vertical gradient)…
        let top =
            (0..b.area.height).find(|&y| (0..b.area.width).any(|x| b[(x, y)].symbol() == "┌"));
        let top = top.expect("a panel top border");
        assert_ne!(bg(2, top + 1), bg(2, b.area.height - 3), "the panels ramp downwards");
        // …and each row of it is one shade.
        assert_eq!(bg(2, top + 3), bg(4, top + 3));

        // The F-key bar ramps across instead.
        let fkeys = b.area.height - 1;
        assert_ne!(bg(1, fkeys), bg(b.area.width - 2, fkeys), "the F-key bar ramps across");
    }

    #[tokio::test]
    async fn ctrl_f1_f2_hide_panels_but_keep_chrome() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;

        // Both panels visible by default.
        assert_eq!(panel_count(&drawn(&mut st).await), 2);

        // Ctrl-F1 hides the left panel: one panel remains (in its own half).
        st.handle_key(key_ctrl(KeyCode::F(1))).await;
        assert!(st.panel_hidden[0] && !st.panel_hidden[1]);
        assert_eq!(panel_count(&drawn(&mut st).await), 1);

        // Ctrl-F2 hides the right one too: no panels, but the menu bar and the
        // F-key bar stay on screen.
        st.handle_key(key_ctrl(KeyCode::F(2))).await;
        let t = drawn(&mut st).await;
        assert_eq!(panel_count(&t), 0);
        let text = text_of(&t);
        assert!(text.contains("File") && text.contains("Options"), "menu bar remains");
        assert!(text.contains("Help") && text.contains("Quit"), "F-key bar remains");

        // Ctrl-F1 again brings the left panel back.
        st.handle_key(key_ctrl(KeyCode::F(1))).await;
        assert_eq!(panel_count(&drawn(&mut st).await), 1);
    }

    #[tokio::test]
    async fn hiding_active_panel_moves_focus_to_the_visible_one() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        // Focus the left panel, then hide it — focus must move to the right.
        st.active = 0;
        st.handle_key(key_ctrl(KeyCode::F(1))).await;
        assert_eq!(st.active, 1, "focus follows to the still-visible panel");
        // With the left panel hidden, Tab must not move focus onto it.
        st.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)).await;
        assert_eq!(st.active, 1, "Tab skips the hidden panel");
    }

    #[tokio::test]
    async fn console_output_shows_through_a_hidden_panel() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;

        // With no console output, hiding a panel leaves a blank backdrop.
        st.panel_hidden = [true, false];
        assert!(!text_of(&drawn(&mut st).await).contains("PING_MARKER"));

        // Feed the console some output (as a captured command would): it now
        // shows through the hidden (left) panel's half, behind the visible one.
        st.console.feed(b"PING_MARKER output line\r\n");
        let text = text_of(&drawn(&mut st).await);
        assert!(text.contains("PING_MARKER"), "console output visible under the hidden panel");

        // Showing both panels again covers the console (they paint opaquely).
        st.panel_hidden = [false, false];
        assert!(
            !text_of(&drawn(&mut st).await).contains("PING_MARKER"),
            "visible panels occlude the console backdrop"
        );

        // A console line wide enough to reach across both panels' interiors must
        // still be fully occluded — panels clear their cells, so the backdrop
        // can't bleed through cells the listing doesn't fill.
        st.console.feed(&[b'X'; 118]);
        st.console.feed(b"\r\n");
        let wide = "X".repeat(100);
        assert!(
            !text_of(&drawn(&mut st).await).contains(&wide),
            "a wide backdrop line must not bleed through visible panels"
        );
    }

    #[tokio::test]
    async fn a_scrolled_back_console_shows_older_lines_and_an_indicator() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        // Sized like the test terminal, with a known amount of history.
        st.console = crate::console::Console::new(30, 120, 200);
        for i in 0..100 {
            st.console.feed(format!("LINE {i:03}\r\n").as_bytes());
        }
        st.panel_hidden = [true, true];

        let live = text_of(&drawn(&mut st).await);
        assert!(live.contains("LINE 099"), "the live view shows the latest output");
        assert!(!live.contains('↑'), "no indicator while live");

        st.console.scroll_by(30);
        let back = text_of(&drawn(&mut st).await);
        assert!(!back.contains("LINE 099"), "scrolled back past the latest output");
        assert!(back.contains("LINE 050"), "an older line is now in view");
        assert!(back.contains("↑30"), "the indicator names how far back the view is");

        st.console.scroll_to_live();
        let live = text_of(&drawn(&mut st).await);
        assert!(live.contains("LINE 099") && !live.contains('↑'));

        // The mark sits where the backdrop shows, not under a visible panel: in the
        // hidden panel's half, and in the lower half in half-height mode.
        st.console.scroll_by(30);
        st.panel_hidden = [true, false];
        assert!(text_of(&drawn(&mut st).await).contains("↑30"), "one panel hidden");
        st.panel_hidden = [false, true];
        assert!(text_of(&drawn(&mut st).await).contains("↑30"), "the other panel hidden");
        st.panel_hidden = [false, false];
        st.half_height = true;
        assert!(text_of(&drawn(&mut st).await).contains("↑30"), "half-height");
    }

    #[tokio::test]
    async fn hiding_the_command_prompt_gives_its_row_to_the_panels() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.cmd.set("echo marker".to_string());

        // With the prompt on, the line renders on the row above the F-key bar.
        let t = drawn(&mut st).await;
        let h = t.backend().buffer().area.height;
        assert!(row_text(t.backend().buffer(), h - 2).contains("echo marker"));
        let tall = panel_height(t.backend().buffer());

        // Hidden: the row is panel border/listing instead, and each panel is one
        // row taller. (Ctrl-F5's dispatch is covered in `app::state::tests`.)
        st.config.command_prompt = false;
        let t = drawn(&mut st).await;
        assert!(!row_text(t.backend().buffer(), h - 2).contains("echo marker"));
        assert_eq!(panel_height(t.backend().buffer()), tall + 1);
        // The F-key bar still owns the bottom row.
        assert!(row_text(t.backend().buffer(), h - 1).contains("Help"));
    }

    /// Without "Always show the menu bar" the panels take the top row, and the
    /// bar comes up over it only while a menu is open.
    #[tokio::test]
    async fn hiding_the_menu_bar_gives_its_row_to_the_panels() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.config.menu_bar = true;
        st.config.system_status = true;
        let t = drawn(&mut st).await;
        assert!(row_text(t.backend().buffer(), 0).contains("Command"));
        let tall = panel_height(t.backend().buffer());

        st.config.menu_bar = false;
        let t = drawn(&mut st).await;
        let top = row_text(t.backend().buffer(), 0);
        assert!(top.starts_with('┌') && !top.contains("Command"), "{top}");
        assert!(!top.contains("CPU"), "the status widget goes with the bar: {top}");
        assert_eq!(panel_height(t.backend().buffer()), tall + 1);

        // A click on the row is the panels', where a title would have been.
        let click = ratatui::crossterm::event::MouseEvent {
            kind: ratatui::crossterm::event::MouseEventKind::Down(
                ratatui::crossterm::event::MouseButton::Left,
            ),
            column: 8,
            row: 0,
            modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
        };
        st.handle_mouse(click).await;
        assert!(st.menu.is_none(), "there is no bar to click on");

        // F9 still opens the menu, and brings the bar with it.
        let f9 = ratatui::crossterm::event::KeyEvent::new(
            KeyCode::F(9),
            ratatui::crossterm::event::KeyModifiers::NONE,
        );
        st.handle_key(f9).await;
        let top = row_text(drawn(&mut st).await.backend().buffer(), 0);
        assert!(top.contains("Command") && top.contains("CPU"), "{top}");
    }

    #[tokio::test]
    async fn half_height_exposes_the_lower_backdrop() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;

        st.handle_key(key_ctrl(KeyCode::F(4))).await;
        assert!(st.half_height);
        let t = drawn(&mut st).await;
        // Both panels are still present, only shorter.
        assert_eq!(panel_count(&t), 2);
        // The last body row (just above the command line) is blank backdrop.
        let b = t.backend().buffer();
        let body_bottom = b.area.height - 3; // menu(0) … cmd(h-2) … fkeys(h-1)
        let blank = (0..b.area.width).all(|x| b[(x, body_bottom)].symbol() == " ");
        assert!(blank, "half-height leaves the lower body exposed");
    }

    #[tokio::test]
    async fn status_widget_shows_on_wide_screen() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.config.system_status = true;
        st.sampler.sample();
        st.sampler.sample();
        st.init().await;
        let mut t = Terminal::new(TestBackend::new(120, 24)).unwrap();
        t.draw(|f| draw(f, &mut st)).unwrap();
        let text = text_of(&t);
        assert!(text.contains("CPU"), "status CPU label present");
        assert!(text.contains("MEM"), "status MEM present");
    }

    #[tokio::test]
    async fn status_widget_hidden_on_narrow_screen() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.config.system_status = true;
        st.init().await;
        let mut t = Terminal::new(TestBackend::new(70, 24)).unwrap();
        t.draw(|f| draw(f, &mut st)).unwrap();
        assert!(!text_of(&t).contains("CPU"), "no status on narrow screen");
    }

    #[tokio::test]
    async fn panel_shows_disk_usage_and_separator() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.panels[0].disk = Some(crate::vfs::DiskUsage { total: 1000, free: 900 });

        let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
        t.draw(|f| draw(f, &mut st)).unwrap();
        let text = text_of(&t);
        assert!(text.contains("(10%)"), "disk usage percent on the border");
        assert!(text.contains('├') && text.contains('┤'), "mini-status separator");
    }

    #[tokio::test]
    async fn disk_explorer_opens_and_draws() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        let mut dv = crate::disk::DiskView::new(std::path::PathBuf::from("/tmp"));
        dv.scanning = false;
        dv.entries =
            vec![crate::disk::DiskEntry { name: "data".into(), size: 5_000_000, files: vec![] }];
        st.diskview = Some(dv);
        let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
        t.draw(|f| draw(f, &mut st)).unwrap();
        let text = text_of(&t);
        assert!(text.contains("Disk Explorer"), "disk explorer renders over the UI");
        assert!(text.contains("data"), "subdirectory box labeled");
    }

    #[tokio::test]
    async fn process_explorer_opens_and_draws() {
        let (tx, _rx) = async_bridge::channel();
        let mut st = AppState::new(tx);
        st.init().await;
        st.procview = Some(crate::proc::ProcView::new());
        let mut t = Terminal::new(TestBackend::new(120, 30)).unwrap();
        t.draw(|f| draw(f, &mut st)).unwrap();
        let text = text_of(&t);
        assert!(text.contains("Process Explorer"), "explorer renders over the UI");
        // The core panel border shows the CPU name "(N cores)", or "Cores (N)".
        assert!(text.to_lowercase().contains("cores"), "per-core graph present");
        assert!(text.contains("Mem"), "memory graph present");
    }

    #[test]
    fn overwrite_dialog_renders_all_choices() {
        use crate::ops::progress::ConflictInfo;
        use crate::ui::dialog::{Dialog, OverwriteDialog};
        let info = ConflictInfo {
            id: 1,
            name: "test.wav".into(),
            new_path: "~/test.wav".into(),
            new_size: 2822452,
            new_mtime: None,
            old_path: "~/2/test.wav".into(),
            old_size: 2822452,
            old_mtime: None,
        };
        let mut dlg = Dialog::Overwrite(OverwriteDialog::new(info));
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let theme = crate::ui::theme::Theme::mc();
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let text = text_of(&t);
        for needle in [
            "File exists",
            "Overwrite this file?",
            "Yes",
            "Append",
            "Overwrite all files?",
            "Smaller",
            "Size differs",
            "Abort",
        ] {
            assert!(text.contains(needle), "overwrite dialog should show {needle:?}");
        }
    }

    #[test]
    fn command_palette_renders_and_filters() {
        use crate::ui::dialog::{
            CommandPaletteDialog, Dialog, PaletteAction, PaletteCategory, PaletteEntry,
        };
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let entries = vec![
            PaletteEntry::new(
                "Copy",
                PaletteCategory::Command,
                PaletteAction::ToggleBookmarkCurrent,
            ),
            PaletteEntry::new(
                "Compare files",
                PaletteCategory::Command,
                PaletteAction::ToggleBookmarkCurrent,
            ),
            PaletteEntry::new(
                "Theme: Dracula",
                PaletteCategory::Setting,
                PaletteAction::ToggleBookmarkCurrent,
            ),
        ];
        let mut dlg = Dialog::CommandPalette(CommandPaletteDialog::new(entries));
        let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let theme = crate::ui::theme::Theme::mc();
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let text = text_of(&t);
        assert!(text.contains("Command palette"), "shows the title");
        assert!(text.contains("Theme: Dracula"), "lists a settings entry");
        // Typing narrows the list to the matching entries.
        let mut key = |c| dlg.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        key('d');
        key('r');
        key('a');
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let text = text_of(&t);
        assert!(text.contains("Dracula"), "'dra' keeps the Dracula theme entry");
        assert!(!text.contains("Compare files"), "'dra' filters out non-matches");
    }

    #[test]
    fn multi_rename_dialog_previews_new_names() {
        use crate::ui::dialog::{Dialog, MultiRenameDialog};
        use crate::vfs::VfsPath;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let sources = vec![VfsPath::local("/tmp/photo.jpg"), VfsPath::local("/tmp/note.txt")];
        let mut dlg = Dialog::MultiRename(MultiRenameDialog::new(
            sources,
            "20260630".to_string(),
            "143007".to_string(),
            1,
        ));
        let theme = crate::ui::theme::Theme::mc();
        let mut t = Terminal::new(TestBackend::new(100, 24)).unwrap();

        // Default mask "[N].[E]" reproduces the original names.
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let text = text_of(&t);
        for needle in
            ["Multi rename", "Original name", "New name", "photo.jpg", "note.txt", "Execute"]
        {
            assert!(text.contains(needle), "multi-rename dialog should show {needle:?}");
        }

        // Retype the mask to "[N]_[C]" and confirm the preview column reacts and
        // the counter advances per file.
        let mut key = |c: KeyCode| dlg.handle_key(KeyEvent::new(c, KeyModifiers::NONE));
        for _ in 0..7 {
            key(KeyCode::Backspace);
        }
        for c in ['[', 'N', ']', '_', '[', 'C', ']'] {
            key(KeyCode::Char(c));
        }
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let text = text_of(&t);
        assert!(text.contains("photo_1"), "first file gets counter 1");
        assert!(text.contains("note_2"), "second file gets counter 2");
    }

    #[test]
    fn metadata_reaches_the_rename_preview_when_it_arrives() {
        use crate::rename::FileMeta;
        use crate::ui::dialog::{Dialog, MultiRenameDialog};
        use crate::vfs::VfsPath;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let sources = vec![VfsPath::local("/tmp/a.jpg"), VfsPath::local("/tmp/b.jpg")];
        let mut dlg = Dialog::MultiRename(MultiRenameDialog::new(
            sources,
            "20260630".to_string(),
            "143007".to_string(),
            7,
        ));
        let theme = crate::ui::theme::Theme::mc();
        let mut t = Terminal::new(TestBackend::new(100, 24)).unwrap();

        // Ask for the capture date, which nothing has read yet.
        let press = |d: &mut Dialog, c: KeyCode| d.handle_key(KeyEvent::new(c, KeyModifiers::NONE));
        for _ in 0.."[N].[E]".len() {
            press(&mut dlg, KeyCode::Backspace);
        }
        for c in "[EXIF:YMD].[E]".chars() {
            press(&mut dlg, KeyCode::Char(c));
        }
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let before = text_of(&t);
        assert!(before.contains("reading metadata"), "says the read is still running");
        assert!(!before.contains("20240714"), "no date before the read lands");

        // The read lands for this generation.
        let Dialog::MultiRename(d) = &mut dlg else { unreachable!() };
        assert!(d.awaits(7) && !d.awaits(6), "only its own generation is taken");
        let meta: Vec<FileMeta> = ["20240714", "20250101"]
            .iter()
            .map(|ymd| {
                let mut m = FileMeta::default();
                m.extend("exif", [("ymd".to_string(), (*ymd).to_string())]);
                m
            })
            .collect();
        d.set_meta(meta);

        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let after = text_of(&t);
        assert!(after.contains("20240714.jpg"), "first photo renames to its own date");
        assert!(after.contains("20250101.jpg"), "second photo renames to its own date");
        assert!(!after.contains("reading metadata"), "the notice goes once the read is in");
    }

    #[test]
    fn the_rename_placeholder_reference_opens_on_f1() {
        use crate::ui::dialog::{Dialog, MultiRenameDialog};
        use crate::vfs::VfsPath;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut dlg = Dialog::MultiRename(MultiRenameDialog::new(
            vec![VfsPath::local("/tmp/a.jpg")],
            "20260630".to_string(),
            "143007".to_string(),
            1,
        ));
        let theme = crate::ui::theme::Theme::mc();
        // Tall enough for the whole reference, so the assertions are about what
        // it lists rather than about where it happens to be scrolled.
        let mut t = Terminal::new(TestBackend::new(100, 48)).unwrap();
        let press = |d: &mut Dialog, c: KeyCode| d.handle_key(KeyEvent::new(c, KeyModifiers::NONE));

        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        assert!(!text_of(&t).contains("Camera model"), "the reference starts closed");

        press(&mut dlg, KeyCode::F(1));
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        let open = text_of(&t);
        assert!(open.contains("[EXIF:Model]") && open.contains("Camera model"));
        assert!(open.contains("[TAG:Artist]"), "the tag tokens are listed too");
        assert!(open.contains("From a photo's EXIF"), "the groups are headed");
        // It covers the file lists rather than drawing over them.
        assert!(!open.contains("a.jpg"), "the reference replaces the lists while it is up");

        // Esc closes the reference rather than the dialog.
        assert!(matches!(press(&mut dlg, KeyCode::Esc), crate::ui::dialog::DialogResult::None));
        t.draw(|f| dlg.render(f, f.area(), &theme, None)).unwrap();
        assert!(!text_of(&t).contains("Camera model"), "Esc puts the file lists back");
        // A second Esc, with the reference closed, does cancel the dialog.
        assert!(matches!(press(&mut dlg, KeyCode::Esc), crate::ui::dialog::DialogResult::Cancel));
    }

    #[test]
    fn animated_gradient_shifts_with_phase() {
        let mut th = crate::ui::theme::Theme::by_name("Dracula", true);
        th.animated = true;
        th.anim = 0;
        let a = th.gradient_at(5, 20);
        th.anim = 8;
        let b = th.gradient_at(5, 20);
        assert_ne!(a, b, "gradient should move with the animation phase");
    }
}
