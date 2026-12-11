//! A session's terminal as a person would see it.
//!
//! Agent CLIs are full-screen programs: they move the cursor, redraw parts of
//! the screen and animate spinners. Removing escape codes from their raw
//! output glues every frame together, so peeks (phone chat, previews, MCP)
//! read a virtual terminal instead: [`Screen`] feeds the output to a VT100
//! emulator and renders the lines that scrolled away plus the visible screen.

use std::panic::{AssertUnwindSafe, catch_unwind};

/// Lines kept above the visible screen.
pub const SCROLLBACK_LINES: usize = 3000;

/// Largest terminal a session may have. The size comes from whoever starts
/// or views the session (also other machines) and decides how much memory
/// the screen takes.
pub const MAX_ROWS: u16 = 500;
pub const MAX_COLS: u16 = 1000;

pub struct Screen {
    parser: vt100::Parser,
}

impl Screen {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new(
                rows.clamp(2, MAX_ROWS),
                cols.clamp(2, MAX_COLS),
                SCROLLBACK_LINES,
            ),
        }
    }

    pub fn process(&mut self, bytes: &[u8]) {
        let ok = catch_unwind(AssertUnwindSafe(|| self.parser.process(bytes))).is_ok();
        if !ok {
            // A sequence the emulator chokes on: start over rather than die.
            let (rows, cols) = self.parser.screen().size();
            self.parser = vt100::Parser::new(rows, cols, SCROLLBACK_LINES);
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        if rows >= 2 && cols >= 2 {
            self.parser
                .screen_mut()
                .set_size(rows.min(MAX_ROWS), cols.min(MAX_COLS));
        }
    }

    /// Scrollback and screen as plain text: wrapped rows joined, trailing
    /// spaces and blank lines at the end removed.
    pub fn text(&mut self) -> String {
        let screen = self.parser.screen_mut();
        let (rows, cols) = screen.size();
        let rows = rows as usize;
        screen.set_scrollback(usize::MAX);
        let mut offset = screen.scrollback();
        let mut lines: Vec<(String, bool)> = Vec::new();
        // At scrollback offset `o`, the top visible row is the `o`-th line
        // from the end of the scrollback.
        while offset > 0 {
            screen.set_scrollback(offset);
            let take = rows.min(offset);
            for (i, row) in screen.rows(0, cols).take(take).enumerate() {
                lines.push((row, screen.row_wrapped(i as u16)));
            }
            offset -= take;
        }
        screen.set_scrollback(0);
        for (i, row) in screen.rows(0, cols).enumerate() {
            lines.push((row, screen.row_wrapped(i as u16)));
        }

        let mut out = String::new();
        let mut continues = false;
        for (row, wrapped) in lines {
            if !continues && !out.is_empty() {
                out.push('\n');
            }
            if wrapped {
                out.push_str(&row);
            } else {
                out.push_str(row.trim_end());
            }
            continues = wrapped;
        }
        let trimmed = out.trim_end().len();
        out.truncate(trimmed);
        out
    }

    /// Just the visible screen (cheap; for prompt detection).
    pub fn visible(&self) -> String {
        let screen = self.parser.screen();
        let (_, cols) = screen.size();
        let rows: Vec<String> = screen
            .rows(0, cols)
            .map(|r| r.trim_end().to_string())
            .collect();
        rows.join("\n").trim_end().to_string()
    }

    /// The end of [`Self::text`], at most `max_bytes` long (cut at a line).
    pub fn tail(&mut self, max_bytes: usize) -> String {
        let text = self.text();
        if text.len() <= max_bytes {
            return text;
        }
        let mut start = text.len() - max_bytes;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        match text[start..].find('\n') {
            Some(nl) => text[start + nl + 1..].to_string(),
            None => text[start..].to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redraws_show_the_last_frame() {
        let mut screen = Screen::new(5, 40);
        screen.process(b"$ codex\r\n");
        // A spinner redrawn in place, like agent CLIs do.
        for frame in ["Waiting", "Waiting.", "Waiting..", "Working"] {
            screen.process(format!("\x1b[3;1H\x1b[2K\x1b[38;2;90;90;90m{frame}\x1b[0m").as_bytes());
        }
        assert_eq!(screen.text(), "$ codex\n\nWorking");
    }

    #[test]
    fn scrolled_lines_stay_and_wraps_join() {
        let mut screen = Screen::new(3, 10);
        for i in 1..=5 {
            screen.process(format!("line {i}\r\n").as_bytes());
        }
        screen.process(b"0123456789abcdef");
        assert_eq!(
            screen.text(),
            "line 1\nline 2\nline 3\nline 4\nline 5\n0123456789abcdef"
        );
        assert_eq!(screen.tail(25), "line 5\n0123456789abcdef");
        // The visible rows as they are (prompt detection only).
        assert_eq!(screen.visible(), "line 5\n0123456789\nabcdef");
    }

    #[test]
    #[ignore]
    fn render_recording() {
        // AGONSO_RAW=<file> AGONSO_SIZE=40x120 cargo test render_recording -- --ignored --nocapture
        let raw = std::fs::read(std::env::var("AGONSO_RAW").unwrap()).unwrap();
        let size = std::env::var("AGONSO_SIZE").unwrap_or("40x120".into());
        let (rows, cols) = size.split_once('x').unwrap();
        let mut screen = Screen::new(rows.parse().unwrap(), cols.parse().unwrap());
        screen.process(&raw);
        println!("{}", screen.tail(6000));
    }
}
