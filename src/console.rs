//! The command-line **console backdrop**.
//!
//! A shell (the same one `Ctrl-O` drops into — see [`crate::shell`]) runs in a
//! pseudo-terminal for the life of the program, feeding a headless terminal
//! emulator ([`vt100`]) whose screen is drawn *behind* the panels: hide a panel
//! (`Ctrl-F1` / `Ctrl-F2`) or switch to half-height (`Ctrl-F4`) and the live
//! shell output shows through, Norton-Commander style.
//!
//! There can be **several** shells at once — the local subshell plus one per open
//! SFTP/SCP session. Each owns its own emulator; the backdrop shows whichever is
//! *current* (the shell you last ran a command in / dropped into), swapped with
//! [`Console::set_current`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use vt100::Parser;

/// A shell's emulator plus a "has produced output" flag (so the backdrop stays
/// blank until the shell is first used).
#[derive(Clone)]
pub struct ConsoleFeed {
    pub parser: Arc<Mutex<Parser>>,
    pub used: Arc<AtomicBool>,
}

impl ConsoleFeed {
    /// A fresh blank emulator of `rows` x `cols`, keeping up to `scrollback`
    /// lines of history that have scrolled off the top (`0` keeps none).
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Self {
        ConsoleFeed {
            parser: Arc::new(Mutex::new(Parser::new(rows.max(1), cols.max(1), scrollback))),
            used: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// The console backdrop: a handle to whichever shell's emulator is currently
/// shown behind the panels.
pub struct Console {
    current: Mutex<ConsoleFeed>,
}

impl Console {
    /// A blank console sized to `rows` x `cols` (kept in step with the terminal
    /// by [`Console::resize`]), keeping `scrollback` lines of history.
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Self {
        Console { current: Mutex::new(ConsoleFeed::new(rows, cols, scrollback)) }
    }

    /// Make `feed` the shell whose screen the backdrop shows (called when the
    /// active shell changes — local ↔ a remote session).
    pub fn set_current(&self, feed: ConsoleFeed) {
        if let Ok(mut cur) = self.current.lock() {
            *cur = feed;
        }
    }

    /// The current shell's emulator, for rendering the backdrop.
    pub fn parser(&self) -> Arc<Mutex<Parser>> {
        self.current
            .lock()
            .map(|c| c.parser.clone())
            .unwrap_or_else(|_| Arc::new(Mutex::new(Parser::new(1, 1, 0))))
    }

    /// Whether the current shell has produced any output (rendering is skipped
    /// until so).
    pub fn is_used(&self) -> bool {
        self.current.lock().map(|c| c.used.load(Ordering::Relaxed)).unwrap_or(false)
    }

    /// Resize the current emulated screen (no-op when already that size). Kept
    /// equal to the subshell PTY's size.
    pub fn resize(&self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        if let Ok(cur) = self.current.lock()
            && let Ok(mut p) = cur.parser.lock()
            && p.screen().size() != (rows, cols)
        {
            // A scrolled view has no sensible meaning in a differently sized screen.
            p.screen_mut().set_scrollback(0);
            p.screen_mut().set_size(rows, cols);
        }
    }

    /// How many lines the current shell's view is scrolled back from the live
    /// screen (`0` = live).
    pub fn scroll_offset(&self) -> usize {
        self.parser().lock().map(|p| p.screen().scrollback()).unwrap_or(0)
    }

    /// Scroll the current shell's view by `lines`: positive goes back into
    /// history, negative towards the live screen. Clamped to the history held
    /// (the alternate screen has none, so a full-screen program is never scrolled).
    pub fn scroll_by(&self, lines: isize) {
        let parser = self.parser();
        let Ok(mut p) = parser.lock() else { return };
        let next = (p.screen().scrollback() as isize).saturating_add(lines).max(0) as usize;
        p.screen_mut().set_scrollback(next);
    }

    /// Return the current shell's view to the live screen.
    pub fn scroll_to_live(&self) {
        if let Ok(mut p) = self.parser().lock() {
            p.screen_mut().set_scrollback(0);
        }
    }

    /// Feed bytes straight into the current emulator (used by tests and to seed
    /// the screen; the live console is driven by each shell's reader).
    #[cfg(test)]
    pub fn feed(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Ok(cur) = self.current.lock() {
            if let Ok(mut p) = cur.parser.lock() {
                p.process(bytes);
            }
            cur.used.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_and_exposes_text() {
        let c = Console::new(24, 80, 0);
        assert!(!c.is_used(), "blank console is unused");
        c.feed(b"hello world\r\n");
        assert!(c.is_used());
        let parser = c.parser();
        let p = parser.lock().unwrap();
        let screen = p.screen();
        let row0: String =
            (0..11).filter_map(|col| screen.cell(0, col)).map(|cell| cell.contents()).collect();
        assert_eq!(row0, "hello world");
    }

    #[test]
    fn resize_changes_the_screen_size() {
        let c = Console::new(24, 80, 0);
        c.resize(10, 40);
        assert_eq!(c.parser().lock().unwrap().screen().size(), (10, 40));
        // Zero dimensions are clamped to at least one row/column.
        c.resize(0, 0);
        assert_eq!(c.parser().lock().unwrap().screen().size(), (1, 1));
    }

    /// The text of row `r` of the (scrolled) view, trailing blanks trimmed.
    fn row_text(c: &Console, r: u16) -> String {
        let parser = c.parser();
        let p = parser.lock().unwrap();
        let (_, cols) = p.screen().size();
        let s: String =
            (0..cols).filter_map(|col| p.screen().cell(r, col)).map(|x| x.contents()).collect();
        s.trim_end().to_string()
    }

    fn feed_lines(c: &Console, n: usize) {
        for i in 0..n {
            c.feed(format!("line {i}\r\n").as_bytes());
        }
    }

    #[test]
    fn scrolling_back_shows_history_and_clamps() {
        let c = Console::new(5, 20, 100);
        feed_lines(&c, 20);
        assert_eq!(c.scroll_offset(), 0, "output leaves the view live");
        // 20 lines through a 5-row screen: the live rows are lines 16-19 and the
        // blank cursor row, and the 16 lines above went into the history.
        assert_eq!(row_text(&c, 0), "line 16");
        c.scroll_by(3);
        assert_eq!(c.scroll_offset(), 3);
        assert_eq!(row_text(&c, 0), "line 13");
        // Forward again, then past either end: clamped, never wrapping.
        c.scroll_by(-1);
        assert_eq!(c.scroll_offset(), 2);
        c.scroll_by(-50);
        assert_eq!(c.scroll_offset(), 0);
        c.scroll_by(1000);
        assert_eq!(c.scroll_offset(), 16, "no further back than the history held");
        assert_eq!(row_text(&c, 0), "line 0");
        c.scroll_to_live();
        assert_eq!(c.scroll_offset(), 0);
        assert_eq!(row_text(&c, 0), "line 16");
    }

    #[test]
    fn a_scrolled_view_stays_on_the_same_lines_as_output_arrives() {
        let c = Console::new(5, 20, 100);
        feed_lines(&c, 20);
        c.scroll_by(4);
        let before = row_text(&c, 0);
        feed_lines(&c, 3);
        assert_eq!(row_text(&c, 0), before, "new output must not drag the view along");
        assert_eq!(c.scroll_offset(), 7, "the offset grows with the history");
    }

    #[test]
    fn zero_scrollback_keeps_no_history() {
        let c = Console::new(5, 20, 0);
        feed_lines(&c, 20);
        c.scroll_by(5);
        assert_eq!(c.scroll_offset(), 0);
        assert_eq!(row_text(&c, 0), "line 16");
    }

    #[test]
    fn resizing_returns_the_view_to_live() {
        let c = Console::new(5, 20, 100);
        feed_lines(&c, 20);
        c.scroll_by(4);
        c.resize(6, 20);
        assert_eq!(c.scroll_offset(), 0);
    }

    #[test]
    fn set_current_swaps_the_shown_shell() {
        let c = Console::new(24, 80, 0);
        c.feed(b"local-shell\r\n");
        // Switch to a second (remote) shell's blank emulator.
        let remote = ConsoleFeed::new(24, 80, 0);
        remote.parser.lock().unwrap().process(b"remote-shell\r\n");
        remote.used.store(true, Ordering::Relaxed);
        c.set_current(remote.clone());
        let parser = c.parser();
        let p = parser.lock().unwrap();
        let row0: String =
            (0..12).filter_map(|col| p.screen().cell(0, col)).map(|cell| cell.contents()).collect();
        assert_eq!(row0, "remote-shell", "backdrop now shows the current shell");
    }
}
