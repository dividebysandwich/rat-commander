//! Rendering for the internal editor.

use super::EditorState;
use crate::ui::theme::Theme;
use crate::util::text::{ellipsize, pad_right};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// [`draw`] with the hardware cursor placed, for tests that draw the editor alone.
#[cfg(test)]
pub fn render(f: &mut Frame, area: Rect, ed: &mut EditorState, theme: &Theme) {
    if let Some(p) = draw(f, area, ed, theme) {
        f.set_cursor_position(p);
    }
}

/// Draw the editor into `area`. Returns where the hardware cursor goes, for
/// the caller to place — unless a dialog is drawn over the editor, whose own
/// caret (or none) is the one to show.
pub fn draw(f: &mut Frame, area: Rect, ed: &mut EditorState, theme: &Theme) -> Option<Position> {
    if area.height < 3 {
        return None;
    }
    // With the menu bar always shown, it has the top row and the status line
    // moves down one — unless that would leave no row for the text.
    ed.menu_area = Rect { height: 1, ..area };
    ed.menu_bar_shown = ed.options().menu_bar && area.height > 3;
    let bar_h = u16::from(ed.menu_bar_shown);
    if ed.menu_bar_shown {
        let titles = crate::editor::menu::titles();
        crate::ui::menubar::render_titles(f, ed.menu_area, theme, &titles, false);
    }
    let status = Rect { y: area.y + bar_h, height: 1, ..area };
    let body = Rect { y: status.y + 1, height: area.height - 2 - bar_h, ..area };
    let footer = Rect { y: area.y + area.height - 1, height: 1, ..area };
    // A JSON file's text gives up its first columns to the error gutter —
    // always, not only while there are errors, so the text never shifts
    // sideways as they come and go. Recorded before anything measures the text
    // area, so scrolling and the mouse see the narrower one.
    let gutter_w =
        if ed.checked() && !ed.sheet_active() { CHECK_GUTTER.min(body.width) } else { 0 };
    let gutter = Rect { width: gutter_w, ..body };
    let text_area = Rect { x: body.x + gutter_w, width: body.width - gutter_w, ..body };
    // One page for the background gradient, however the template tree or a
    // full-width cursor bar cuts across it.
    crate::ui::gradient::mark_surface(crate::ui::theme::GradRole::PanelBg, body);

    ed.view_rows = text_area.height as usize;
    ed.view_cols = text_area.width as usize;
    ed.text_area = text_area;
    ed.footer_area = footer;

    // An audio file's tags are a page of their own, and they come first: the
    // byte editor, if one has been opened at all, is behind them and Alt-T is
    // what brings it forward.
    if ed.tags_active() {
        let name = ed.name.clone();
        let dirty = ed.dirty;
        let caret = ed.tags.as_mut().and_then(|te| {
            crate::tags::render::render_status(f, status, &name, te, dirty, theme);
            crate::tags::render::render(f, text_area, te, theme)
        });
        render_footer(f, footer, ed, theme);
        if ed.help_open() {
            render_help(f, area, theme);
            return None;
        }
        if render_menu(f, area, ed, theme) {
            return None;
        }
        // Only show the caret while a value is actually being typed into.
        return caret.filter(|_| ed.tags.as_ref().is_some_and(|t| t.editing()));
    }

    if ed.is_hex() {
        // The inspector and the template panel take the room beside or below
        // the bytes.
        let hex_w = super::hex::HexGeom::for_len(ed.hex.as_ref().map_or(0, |h| h.len)).width();
        let layout = super::inspector::hex_layout(
            text_area,
            hex_w,
            ed.insp.shown,
            ed.template_panel(),
            ed.inspector_focus(),
            ed.template_focus(),
        );
        let hex_area = layout.hex;
        ed.text_area = hex_area;
        ed.view_rows = hex_area.height as usize;
        ed.view_cols = hex_area.width as usize;
        ed.tpl_area = layout.template.unwrap_or_default();
        ed.insp.area = layout.inspector.unwrap_or_default();
        let cursor_pos =
            if hex_area.height > 0 { render_hex(f, hex_area, ed, theme) } else { None };
        let insp_caret =
            layout.inspector.and_then(|a| super::inspector::render_panel(f, a, ed, theme));
        let caret = layout.template.and_then(|a| super::template::render_panel(f, a, ed, theme));
        render_hex_status(f, status, ed, theme);
        render_hex_footer(f, footer, ed, theme);
        if ed.help_open() {
            render_help(f, area, theme);
            return None;
        }
        // The open menu takes the top row, as in mcedit, and hides the hardware
        // cursor while it is up.
        if render_menu(f, area, ed, theme) {
            return None;
        }
        return if ed.inspector_focus() {
            insp_caret
        } else if ed.template_focus() {
            caret
        } else {
            cursor_pos
        };
    }

    if ed.sheet_active() {
        let cursor_pos = super::sheet::render(f, text_area, ed, theme);
        super::sheet::render_status(f, status, ed, theme);
        render_footer(f, footer, ed, theme);
        if ed.help_open() {
            render_help(f, area, theme);
            return None;
        }
        if render_menu(f, area, ed, theme) {
            return None;
        }
        return cursor_pos;
    }

    // A just-restored cursor (see `EditorState::restore_position`) is scrolled to
    // the vertical center of the view, once, before the usual visibility clamp.
    if ed.pending_center {
        ed.pending_center = false;
        let line = ed.buf.char_to_line(ed.cursor);
        ed.top_line = line.saturating_sub(ed.view_rows / 2);
        ed.top_sub = 0;
    }
    if ed.wrap() {
        ensure_visible_wrapped(ed);
    } else {
        ensure_visible(ed);
    }
    // Highlight up to the bottom of the visible window before drawing.
    let bottom = ed.top_line + ed.view_rows + 1;
    ed.ensure_hl(bottom);
    render_status(f, status, ed, theme);
    let cursor_pos = if ed.wrap() {
        render_text_wrapped(f, text_area, ed, theme)
    } else {
        render_text(f, text_area, ed, theme)
    };
    if gutter_w > 0 {
        render_check_gutter(f, gutter, ed, theme);
    }
    render_footer(f, footer, ed, theme);

    // The F1 help overlay sits above the text and hides the hardware cursor.
    if ed.help_open() {
        render_help(f, area, theme);
        return None;
    }
    if render_menu(f, area, ed, theme) {
        return None;
    }
    cursor_pos
}

/// Draw the F9 pulldown over the top row (where the status line sits, unless the
/// menu bar is always shown), the way mcedit does. Returns whether a menu was open — the caller then leaves
/// the hardware cursor hidden.
fn render_menu(f: &mut Frame, area: Rect, ed: &mut EditorState, theme: &Theme) -> bool {
    let titles = crate::editor::menu::titles();
    let Some(menu) = ed.menu_mut() else {
        return false;
    };
    let bar = Rect { height: 1, ..area };
    crate::ui::menubar::render_titles(f, bar, theme, &titles, true);
    menu.render(f, area, theme);
    true
}

/// A centered modal listing the editor's keyboard shortcuts (F1).
fn render_help(f: &mut Frame, area: Rect, theme: &Theme) {
    use ratatui::widgets::{Block, BorderType, Borders, Clear};
    let help = super::EDITOR_HELP;
    // Width = widest "keys  description" line (+ padding); height = rows + border.
    let key_w = help.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    let inner_w = help.iter().map(|(_k, d)| key_w + 2 + d.chars().count()).max().unwrap_or(20);
    let w = (inner_w as u16 + 4).min(area.width.saturating_sub(2));
    let h = (help.len() as u16 + 2).min(area.height.saturating_sub(2));
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect { x, y, width: w, height: h };
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.dialog_border_fg).bg(theme.dialog_border_bg))
        .title(Span::styled(
            " Editor shortcuts ",
            Style::default()
                .fg(theme.dialog_title)
                .bg(theme.dialog_border_bg)
                .add_modifier(Modifier::BOLD),
        ))
        .title_alignment(ratatui::layout::Alignment::Center)
        .style(Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg));
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let key_style =
        Style::default().fg(theme.header_fg).bg(theme.dialog_bg).add_modifier(Modifier::BOLD);
    let desc_style = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let mut lines: Vec<Line> = Vec::with_capacity(help.len());
    for (k, d) in help {
        let pad = " ".repeat(key_w + 2 - k.chars().count());
        lines.push(Line::from(vec![
            Span::styled(format!(" {k}"), key_style),
            Span::styled(pad, desc_style),
            Span::styled((*d).to_string(), desc_style),
        ]));
    }
    f.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.dialog_bg)), inner);
}

/// Render the hex view (offset | bytes | ascii). Returns the hardware cursor
/// position on the active nibble/char, if visible.
fn render_hex(f: &mut Frame, area: Rect, ed: &mut EditorState, theme: &Theme) -> Option<Position> {
    let rows = area.height as usize;
    let bpr = super::hex::BYTES_PER_ROW;
    let geom = super::hex::HexGeom::for_len(ed.hex.as_ref().map_or(0, |h| h.len));
    // Scroll first, so the template colours are fetched for the rows drawn.
    if let Some(h) = ed.hex.as_mut() {
        let cur_row = h.cursor / bpr;
        let top_row = h.top / bpr;
        if cur_row < top_row {
            h.top = cur_row * bpr;
        } else if rows > 0 && cur_row >= top_row + rows as u64 {
            h.top = (cur_row + 1 - rows as u64) * bpr;
        }
    }
    let top = ed.hex.as_ref().map_or(0, |h| h.top);
    let (tints, selected) = ed.template_byte_styles(top, rows * bpr as usize, theme);
    // The inspector's selected value, while it has the keys, over the tree's.
    let selected = ed.inspector_range().or(selected);
    let h = ed.hex.as_mut().unwrap();
    h.view_rows = rows;
    let window = h.window(h.top, rows * bpr as usize);

    let normal = Style::default().fg(theme.text_fg).bg(theme.panel_bg);
    let offset_style = Style::default().fg(theme.header_fg).bg(theme.panel_bg);
    let sep = Style::default().fg(theme.panel_border).bg(theme.panel_bg);
    let active = theme.cursor; // highlighted cell in the focused pane
    let inactive =
        Style::default().fg(theme.panel_bg).bg(theme.panel_border).add_modifier(Modifier::BOLD);
    // The bytes of the variable selected in the template tree.
    let in_selection =
        |off: u64| selected.is_some_and(|(s, n)| off >= s && off < s.saturating_add(n.max(1)));
    let byte_style = |off: u64| -> Style {
        if in_selection(off) {
            return theme.cursor_inactive;
        }
        tints.get((off - top) as usize).copied().flatten().unwrap_or(normal)
    };

    // `window` can come back shorter than `len` implies (the file shrank under
    // us, or a read failed), so index it rather than trusting the length.
    let cell = |off: u64| -> Option<u8> {
        if off < h.len { window.get((off - h.top) as usize).copied() } else { None }
    };

    let mut lines: Vec<Line> = Vec::with_capacity(rows);
    for r in 0..rows {
        let base = h.top + r as u64 * bpr;
        let mut spans: Vec<Span> = Vec::new();
        spans.push(Span::styled(format!("{base:0w$X}", w = geom.off_w as usize), offset_style));
        spans.push(Span::styled("  ", sep));
        for j in 0..bpr {
            let off = base + j;
            let (txt, present) = match cell(off) {
                Some(b) => (format!("{b:02X}"), true),
                None => ("  ".to_string(), false),
            };
            let st = if off == h.cursor {
                if h.ascii_pane { inactive } else { active }
            } else if present {
                byte_style(off)
            } else {
                normal
            };
            spans.push(Span::styled(txt, st));
            // A gap inside one variable's colour stays that colour.
            let gap_style =
                if present && cell(off + 1).is_some() && j != 7 && st != active && st != inactive {
                    let next = byte_style(off + 1);
                    if next == st { st } else { sep }
                } else {
                    sep
                };
            spans.push(Span::styled(if j == 7 { "  " } else { " " }, gap_style));
        }
        spans.push(Span::styled("|", sep));
        for j in 0..bpr {
            let off = base + j;
            let (ch, present) = match cell(off) {
                Some(b) if (0x20..0x7f).contains(&b) => (b as char, true),
                Some(_) => ('.', true),
                None => (' ', false),
            };
            let st = if present && off == h.cursor {
                if h.ascii_pane { active } else { inactive }
            } else if present {
                byte_style(off)
            } else {
                normal
            };
            spans.push(Span::styled(ch.to_string(), st));
        }
        spans.push(Span::styled("|", sep));
        lines.push(Line::from(spans));
    }
    f.render_widget(
        Paragraph::new(lines).style(Style::default().fg(theme.text_fg).bg(theme.panel_bg)),
        area,
    );

    // Hardware cursor on the active nibble / ascii cell.
    let (cur_row, new_top_row) = (h.cursor / bpr, h.top / bpr);
    if cur_row >= new_top_row {
        let rrow = (cur_row - new_top_row) as u16;
        let j = (h.cursor % bpr) as u16;
        let x = if h.ascii_pane {
            geom.ascii_col(j)
        } else {
            geom.hex_col(j) + u16::from(h.nibble_low)
        };
        if (rrow as usize) < rows && x < area.width {
            return Some(Position::new(area.x + x, area.y + rrow));
        }
    }
    None
}

fn render_hex_status(f: &mut Frame, area: Rect, ed: &mut EditorState, theme: &Theme) {
    let tpl = ed.template_status().map(|t| format!("  Template: {t}")).unwrap_or_default();
    let tree = ed.template_focus();
    let inspector = ed.inspector_focus();
    let reserve = 56 + tpl.chars().count() as u16;
    let name = ellipsize(&ed.name, area.width.saturating_sub(reserve).max(4) as usize);
    let h = ed.hex.as_mut().unwrap();
    let cur = h.cursor;
    let byte = match h.byte_at(cur) {
        Some(b) => format!("0x{b:02X} {b:>3}"),
        None => "--".to_string(),
    };
    let pane = if inspector {
        "INSPECTOR"
    } else if tree {
        "TEMPLATE"
    } else if h.ascii_pane {
        "ASCII"
    } else {
        "HEX"
    };
    let flags =
        format!("{}{}", if h.dirty { "[+]" } else { "   " }, if h.readonly { " [RO]" } else { "" });
    let text =
        format!(" HEX {flags} {name}  Off 0x{cur:08X}/{:X}  Byte {byte}  pane:{pane}{tpl} ", h.len);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            pad_right(&text, area.width as usize),
            theme.menubar.add_modifier(Modifier::BOLD),
        ))),
        area,
    );
}

fn render_hex_footer(f: &mut Frame, area: Rect, ed: &EditorState, theme: &Theme) {
    if ed.status.is_empty() {
        // Same F-key bar as text mode, showing only the supported functions.
        let labels = ed.footer_labels();
        crate::ui::fkeys::render(f, area, &labels, theme);
    } else {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_right(&ed.status, area.width as usize),
                theme.fkey_label,
            ))),
            area,
        );
    }
}

fn ensure_visible(ed: &mut EditorState) {
    let line = ed.buf.char_to_line(ed.cursor);
    let col = ed.cursor - ed.buf.line_to_char(line);
    ed.top_line = crate::util::scroll::scroll_to_visible(ed.top_line, line, ed.view_rows);
    ed.left_col = crate::util::scroll::scroll_to_visible(ed.left_col, col, ed.view_cols);
}

/// Columns the JSON error gutter takes: the mark and a space.
const CHECK_GUTTER: u16 = 2;

/// The mark a line with only schema errors gets in the gutter.
const SCHEMA_MARK: &str = "!";

/// The mark a line with a syntax error gets in the gutter.
const ERROR_MARK: &str = "✗";

/// The gutter beside a JSON file's text: a mark on each line an error starts
/// on (on the first row of a wrapped line).
fn render_check_gutter(f: &mut Frame, area: Rect, ed: &EditorState, theme: &Theme) {
    let blank = Style::default().bg(theme.panel_bg);
    let mark = Style::default().fg(theme.error_fg).bg(theme.panel_bg).add_modifier(Modifier::BOLD);
    let warn = Style::default().fg(theme.hotkey_fg).bg(theme.panel_bg).add_modifier(Modifier::BOLD);
    let total = ed.buf.len_lines();
    let mut pos = Some((ed.top_line, if ed.wrap() { ed.top_sub } else { 0 }));
    let mut lines = Vec::with_capacity(area.height as usize);
    for _ in 0..area.height {
        // A syntax error marks the line ✗; a schema error only, !.
        let on_line = match pos {
            Some((line, 0)) if line < total => ed.check_errors_on_line(line),
            _ => &[],
        };
        let row = if on_line.iter().any(|d| !d.schema) {
            Line::from(vec![Span::styled(ERROR_MARK, mark), Span::styled(" ", blank)])
        } else if !on_line.is_empty() {
            Line::from(vec![Span::styled(SCHEMA_MARK, warn), Span::styled(" ", blank)])
        } else {
            Line::from(Span::styled(" ".repeat(area.width as usize), blank))
        };
        lines.push(row);
        pos = pos.and_then(
            |(line, sub)| {
                if ed.wrap() { ed.vis_next(line, sub) } else { Some((line + 1, 0)) }
            },
        );
    }
    f.render_widget(Paragraph::new(lines).style(blank), area);
}

/// The columns of `line` an error underlines, as `[from, to)` char columns and
/// whether it is a schema error — syntax errors first, so they win where both
/// cover a character.
fn error_columns(
    ed: &EditorState,
    line: usize,
    line_start: usize,
    len: usize,
) -> Vec<(usize, usize, bool)> {
    let mut cols: Vec<(usize, usize, bool)> = ed
        .check_errors_on_line(line)
        .iter()
        .filter_map(|d| {
            // A check of text that has changed since can point past the line.
            let from = d.start.checked_sub(line_start)?;
            (from < len.max(1))
                .then(|| (from, (d.end - line_start).min(len.max(from + 1)), d.schema))
        })
        .collect();
    cols.sort_by_key(|c| c.2);
    cols
}

/// How a character an error covers is drawn: in the error colour (the warning
/// colour for a schema error), underlined in it too.
fn error_style(theme: &Theme, bg: ratatui::style::Color, schema: bool) -> Style {
    let color = if schema { theme.hotkey_fg } else { theme.error_fg };
    Style::default().fg(color).bg(bg).add_modifier(Modifier::UNDERLINED).underline_color(color)
}

fn render_status(f: &mut Frame, area: Rect, ed: &EditorState, theme: &Theme) {
    let line = ed.buf.char_to_line(ed.cursor);
    let col = ed.cursor - ed.buf.line_to_char(line);
    let total = ed.buf.len_lines();
    let code = match ed.buf.char_at(ed.cursor) {
        Some('\n') => "C= 10 0x0A".to_string(),
        Some(c) => format!("C={:>3} 0x{:02X}", c as u32, c as u32),
        None => "C= <EOF>".to_string(),
    };
    let dirty = if ed.dirty { "[+]" } else { "   " };
    let wrap = if ed.wrap() { " WRAP" } else { "" };
    let mode = if ed.overwrite() { " OVR" } else { "" };
    let enc = match ed.encoding() {
        crate::editor::encoding::TextEncoding::Utf8 => "",
        crate::editor::encoding::TextEncoding::Windows1252 => " CP1252",
    };
    let name = ellipsize(&ed.name, area.width.saturating_sub(58) as usize);
    let position =
        format!(" {name} {dirty}{wrap}{mode}{enc}  Ln {}/{}  Col {}", line + 1, total, col + 1,);
    let style = theme.menubar.add_modifier(Modifier::BOLD);
    let width = area.width as usize;
    // A JSON file's errors: how many, and what the one at the cursor is — in
    // place of the character code and offset, which say little next to it.
    let errors = ed.check_errors();
    let explained = ed.check_error_at_cursor();
    let spans = if ed.checked() && (!errors.is_empty() || explained.is_some()) {
        let bg = theme.menubar.bg.unwrap_or(theme.panel_bg);
        let schema = errors.iter().filter(|d| d.schema).count();
        let syntax = errors.len() - schema;
        let color = if syntax > 0 { theme.error_fg } else { theme.hotkey_fg };
        let alert = style.fg(crate::ui::theme::readable_on(color, bg));
        let count = match (syntax, schema) {
            (s, 0) => format!("  {ERROR_MARK} {s}"),
            (0, n) => format!("  {SCHEMA_MARK} {n}"),
            (s, n) => format!("  {ERROR_MARK} {s}  {SCHEMA_MARK} {n}"),
        };
        let message = explained.map_or(String::new(), |d| format!("  {}", d.message));
        let head_w = unicode_width::UnicodeWidthStr::width(position.as_str());
        let tail = pad_right(&format!("{count}{message} "), width.saturating_sub(head_w));
        vec![Span::styled(position, style), Span::styled(tail, alert)]
    } else {
        let text = format!("{position}  {code}  Ofs {} ", ed.cursor);
        vec![Span::styled(pad_right(&text, width), style)]
    };
    f.render_widget(Paragraph::new(Line::from(spans)).style(style), area);
}

/// Render the text body. Returns the hardware cursor position, if on screen.
/// Background for a line matched by the search dialog's "Find all": the theme's
/// inactive-cursor bar, i.e. the shade the panels already use for "highlighted,
/// but not where you are". Reusing it means every theme — including a user's own
/// — gets a sensible colour without a new field to define.
fn found_line_bg(theme: &Theme) -> ratatui::style::Color {
    theme.cursor_inactive.bg.unwrap_or(theme.panel_bg)
}

/// Where a line's trailing whitespace starts, for the "visible trailing spaces"
/// option — or `usize::MAX` when the option is off or the line has none.
fn trailing_start(chars: &[char], enabled: bool) -> usize {
    if !enabled || chars.is_empty() {
        return usize::MAX;
    }
    match chars.iter().rposition(|c| !c.is_whitespace()) {
        Some(last) if last + 1 < chars.len() => last + 1,
        Some(_) => usize::MAX,
        // An all-whitespace line is trailing whitespace from its first column.
        None => 0,
    }
}

/// What a buffer character is actually drawn as, and whether it should take the
/// dimmed "whitespace marker" colour. A tab is always substituted: left as-is it
/// would be a zero-width control character in the cell grid, throwing every
/// column after it out of step with the cursor.
fn display_char(c: char, trailing: bool, show_tabs: bool) -> (char, bool) {
    if c == '\t' {
        return if show_tabs {
            ('\u{2192}', true)
        } else if trailing {
            ('\u{00b7}', true)
        } else {
            (' ', false)
        };
    }
    if c == ' ' && trailing {
        return ('\u{00b7}', true);
    }
    // Any other control character (a stray ESC, the C1 range a non-UTF-8 file
    // can bring in) would be sent to the terminal as is — an escape sequence
    // waiting to happen, and a cell that does not advance. Show a marker.
    if c.is_control() && c != '\n' && c != '\r' {
        return ('\u{00bf}', true);
    }
    (c, false)
}

fn render_text(f: &mut Frame, area: Rect, ed: &EditorState, theme: &Theme) -> Option<Position> {
    let normal = Style::default().fg(theme.text_fg).bg(theme.panel_bg);
    let found_bg = found_line_bg(theme);
    // The selected block follows the theme's selection bar (like the panel
    // cursor) rather than a hardcoded colour.
    let block_style = theme.cursor;
    let block = ed.block_range();
    let cols = area.width as usize;

    let mut lines: Vec<Line> = Vec::with_capacity(area.height as usize);
    for row in 0..area.height as usize {
        let li = ed.top_line + row;
        if li >= ed.buf.len_lines() {
            lines.push(Line::from(Span::styled(" ".repeat(cols), normal)));
            continue;
        }
        let line_start = ed.buf.line_to_char(li);
        // A "Find all" hit tints the whole line, using the theme's inactive-cursor
        // bar — the same "highlighted, but not where you are" shade the panels use.
        let line_bg = if ed.line_found(li) { found_bg } else { theme.panel_bg };
        // A bookmarked line is drawn in the "marked" colour the panels use for
        // selected files, so it stands out without a background of its own.
        let bookmark_fg = ed.line_bookmarked(li).then_some(theme.marked_fg);
        let chars: Vec<char> = ed.buf.line_text(li).chars().collect();
        let trail_from = trailing_start(&chars, ed.show_trailing_spaces());
        let errors = error_columns(ed, li, line_start, chars.len());
        // Syntax foreground per character (None ⇒ all `text_fg`).
        let mut fg = ed.line_fg(li, chars.len(), theme.text_fg);
        // Tint the `#` of any hex-color token with its own color, regardless of
        // syntax highlighting.
        let hashes = crate::ui::hexcolor::hex_color_hashes(&chars);
        if !hashes.is_empty() {
            let v = fg.get_or_insert_with(|| vec![theme.text_fg; chars.len()]);
            if v.len() < chars.len() {
                v.resize(chars.len(), theme.text_fg);
            }
            for (i, color) in hashes {
                v[i] = color;
            }
        }

        // Build styled runs across the visible columns, breaking on style change.
        let mut spans: Vec<Span> = Vec::new();
        let mut run = String::new();
        let mut run_style = normal;
        for vc in 0..cols {
            let ci = ed.left_col + vc;
            let (ch, style) = if ci < chars.len() {
                let abs = line_start + ci;
                let (dch, marker) = display_char(chars[ci], ci >= trail_from, ed.show_tabs());
                if block.map(|(s, e)| abs >= s && abs < e).unwrap_or(false) {
                    (dch, block_style)
                } else if let Some(&(_, _, schema)) =
                    errors.iter().find(|&&(a, b, _)| ci >= a && ci < b)
                {
                    (dch, error_style(theme, line_bg, schema))
                } else if marker {
                    (dch, Style::default().fg(theme.panel_border).bg(line_bg))
                } else {
                    let color = bookmark_fg
                        .unwrap_or_else(|| fg.as_ref().map(|v| v[ci]).unwrap_or(theme.text_fg));
                    (dch, Style::default().fg(color).bg(line_bg))
                }
            } else {
                // Pad to the full width in the line's own colour, so a highlighted
                // line reads as one bar rather than stopping at its last character.
                (' ', Style::default().fg(theme.text_fg).bg(line_bg))
            };
            if style != run_style && !run.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run), run_style));
            }
            run_style = style;
            run.push(ch);
        }
        if !run.is_empty() {
            spans.push(Span::styled(run, run_style));
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.panel_bg)), area);

    // Cursor position (only when not prompting; caller decides).
    let cline = ed.buf.char_to_line(ed.cursor);
    let ccol = ed.cursor - ed.buf.line_to_char(cline);
    if cline >= ed.top_line && ccol >= ed.left_col {
        let y = area.y + (cline - ed.top_line) as u16;
        let x = area.x + (ccol - ed.left_col) as u16;
        if y < area.y + area.height && x < area.x + area.width {
            return Some(Position::new(x, y));
        }
    }
    None
}

/// Adjust the wrap scroll position (`top_line` / `top_sub`) so the cursor's
/// visual row is within the window. Walks at most `view_rows` visual rows.
fn ensure_visible_wrapped(ed: &mut EditorState) {
    ed.left_col = 0;
    let total = ed.buf.len_lines();
    if ed.top_line >= total {
        ed.top_line = total.saturating_sub(1);
        ed.top_sub = 0;
    }
    let tsubs = ed.line_breaks(ed.top_line).len();
    if ed.top_sub >= tsubs {
        ed.top_sub = tsubs - 1;
    }
    let (cl, cs, _) = ed.cursor_visual();
    // Above the window → scroll up to the cursor's row.
    if (cl, cs) < (ed.top_line, ed.top_sub) {
        ed.top_line = cl;
        ed.top_sub = cs;
        return;
    }
    // Count visual rows from the top down to the cursor (capped).
    let mut steps = 0usize;
    let mut pos = (ed.top_line, ed.top_sub);
    while pos != (cl, cs) {
        match ed.vis_next(pos.0, pos.1) {
            Some(p) => {
                pos = p;
                steps += 1;
                if steps >= ed.view_rows {
                    break;
                }
            }
            None => break,
        }
    }
    // At/below the bottom → put the cursor's row on the last visible line.
    if steps >= ed.view_rows {
        let mut top = (cl, cs);
        for _ in 0..ed.view_rows.saturating_sub(1) {
            match ed.vis_prev(top.0, top.1) {
                Some(p) => top = p,
                None => break,
            }
        }
        ed.top_line = top.0;
        ed.top_sub = top.1;
    }
}

/// Render the body with virtual word wrap: each logical line spans one or more
/// screen rows, and every *continued* row ends in a `>` marker. Returns the
/// hardware cursor position, if on screen.
fn render_text_wrapped(
    f: &mut Frame,
    area: Rect,
    ed: &EditorState,
    theme: &Theme,
) -> Option<Position> {
    let normal = Style::default().fg(theme.text_fg).bg(theme.panel_bg);
    let found_bg = found_line_bg(theme);
    // The selected block follows the theme's selection bar (like the panel
    // cursor) rather than a hardcoded colour.
    let block_style = theme.cursor;
    let marker_style = Style::default().fg(theme.header_fg).bg(theme.panel_bg);
    let block = ed.block_range();
    let cols = area.width as usize;
    let total_lines = ed.buf.len_lines();
    let (cl, cs, cvcol) = ed.cursor_visual();

    let mut lines: Vec<Line> = Vec::with_capacity(area.height as usize);
    let mut cursor_screen = None;
    let mut pos = (ed.top_line, ed.top_sub);
    let mut past_end = ed.top_line >= total_lines;
    for row in 0..area.height as usize {
        if past_end {
            lines.push(Line::from(Span::styled(" ".repeat(cols), normal)));
            continue;
        }
        let (line, sub) = pos;
        let breaks = ed.line_breaks(line);
        let start = breaks[sub];
        let end = breaks.get(sub + 1).copied().unwrap_or(ed.buf.line_len(line));
        let has_marker = sub + 1 < breaks.len();
        let line_start = ed.buf.line_to_char(line);
        // A "Find all" hit tints every visual row of the wrapped line.
        let line_bg = if ed.line_found(line) { found_bg } else { theme.panel_bg };
        let bookmark_fg = ed.line_bookmarked(line).then_some(theme.marked_fg);
        let chars: Vec<char> = ed.buf.line_text(line).chars().collect();
        let trail_from = trailing_start(&chars, ed.show_trailing_spaces());
        let errors = error_columns(ed, line, line_start, chars.len());
        let mut fg = ed.line_fg(line, chars.len(), theme.text_fg);
        let hashes = crate::ui::hexcolor::hex_color_hashes(&chars);
        if !hashes.is_empty() {
            let v = fg.get_or_insert_with(|| vec![theme.text_fg; chars.len()]);
            if v.len() < chars.len() {
                v.resize(chars.len(), theme.text_fg);
            }
            for (i, color) in hashes {
                v[i] = color;
            }
        }

        let mut spans: Vec<Span> = Vec::new();
        let mut run = String::new();
        let mut run_style = normal;
        for vc in 0..cols {
            // Reserve the final column for the `>` continuation marker.
            if has_marker && vc + 1 == cols {
                if !run.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut run), run_style));
                }
                spans.push(Span::styled(">".to_string(), marker_style));
                run_style = normal;
                break;
            }
            let ci = start + vc;
            let (ch, style) = if ci < end {
                let abs = line_start + ci;
                let (dch, marker) = display_char(chars[ci], ci >= trail_from, ed.show_tabs());
                if block.map(|(s, e)| abs >= s && abs < e).unwrap_or(false) {
                    (dch, block_style)
                } else if let Some(&(_, _, schema)) =
                    errors.iter().find(|&&(a, b, _)| ci >= a && ci < b)
                {
                    (dch, error_style(theme, line_bg, schema))
                } else if marker {
                    (dch, Style::default().fg(theme.panel_border).bg(line_bg))
                } else {
                    let color = bookmark_fg
                        .unwrap_or_else(|| fg.as_ref().map(|v| v[ci]).unwrap_or(theme.text_fg));
                    (dch, Style::default().fg(color).bg(line_bg))
                }
            } else {
                (' ', normal)
            };
            if style != run_style && !run.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run), run_style));
            }
            run_style = style;
            run.push(ch);
        }
        if !run.is_empty() {
            spans.push(Span::styled(run, run_style));
        }
        lines.push(Line::from(spans));

        if (line, sub) == (cl, cs) {
            let x = area.x + cvcol.min(cols.saturating_sub(1)) as u16;
            cursor_screen = Some(Position::new(x, area.y + row as u16));
        }

        match ed.vis_next(line, sub) {
            Some(p) => pos = p,
            None => past_end = true,
        }
    }
    f.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.panel_bg)), area);
    cursor_screen
}

fn render_footer(f: &mut Frame, area: Rect, ed: &EditorState, theme: &Theme) {
    let width = area.width as usize;
    if ed.status.is_empty() {
        // Same full-width, number+label styling as the main program. Labels
        // reflect the held modifiers (Save→Save as, Hex→Wrap with Shift/Ctrl).
        let labels = ed.footer_labels();
        crate::ui::fkeys::render(f, area, &labels, theme);
    } else {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                pad_right(&ed.status, width),
                theme.fkey_label,
            ))),
            area,
        );
    }
}
