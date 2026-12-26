//! What the person or the script gets to see.

use std::fmt::Write as _;
use std::io::{self, Write as _};

use anyhow::{Context, Result};
use serde_json::Value;

/// With `json`, one object per line and nothing else on standard output. An object from the daemon is
/// passed on as it came, and one of this client's own has the field `client`.
#[derive(Clone, Copy)]
pub(crate) struct Screen {
    pub json: bool,
}

impl Screen {
    /// What was asked for. The text is safe to print already, and may have several lines.
    pub fn show(&self, json: &Value, text: &str) -> Result<()> {
        if self.json {
            return self.object(json);
        }
        self.line(text)
    }

    /// What happens on the way. It stays out of a pipe that takes the text.
    pub fn note(&self, json: &Value, text: &str) -> Result<()> {
        if self.json {
            return self.object(json);
        }
        // Not `eprintln`, which panics when nobody reads it any more.
        let _ = writeln!(io::stderr(), "{text}");
        Ok(())
    }

    /// Something that only a script wants to know.
    pub fn show_json(&self, json: &Value) -> Result<()> {
        if self.json {
            return self.object(json);
        }
        Ok(())
    }

    fn object(&self, json: &Value) -> Result<()> {
        // What is unseen can only be inside a string, where an escape means the same.
        self.line(&printable(&json.to_string()))
    }

    fn line(&self, text: &str) -> Result<()> {
        // Standard output is flushed at the end of each line, also into a pipe.
        writeln!(io::stdout(), "{text}").context("cannot write the output")
    }
}

/// A text from outside on one line, made safe for a terminal: what is invisible or controls the terminal
/// becomes visible.
pub(crate) fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() || is_unseen(c) {
            // Two escapes for a character above U+FFFF, as JSON wants it.
            for unit in c.encode_utf16(&mut [0; 2]) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A text of several lines. All but the first are set in, so that none can pose as a line of its own.
pub(crate) fn paragraph(text: &str) -> String {
    let lines: Vec<_> = text.trim_end().lines().map(printable).collect();
    lines.join("\n  ")
}

/// Whether a character is invisible or directs how others are shown. The same set as in the daemon's
/// `audit.rs`, which says where it comes from.
fn is_unseen(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_text_from_outside_cannot_control_the_terminal() {
        let text = "a\u{1b}[2J\rb\u{202e}c\u{9b}d\u{7}\u{e0041}";
        let safe = "a\\u001b[2J\\u000db\\u202ec\\u009bd\\u0007\\udb40\\udc41";
        assert_eq!(printable(text), safe);
        assert_eq!(printable("two\nlines"), "two\\u000alines");
        // A second line cannot look like the prompt of somebody.
        assert_eq!(paragraph("Done.\n> [phone] x\n"), "Done.\n  > [phone] x");
        for good in ["Работен Mac & co", "修复登录", "✅ done"] {
            assert_eq!(printable(good), good);
        }
    }

    #[test]
    fn client_json_stays_the_same_message_when_it_is_escaped() {
        let message = serde_json::json!({ "text": "a\u{202e}\u{9b}\u{1b}\"\\\u{e0041}\n" });
        let line = printable(&message.to_string());
        assert!(line.is_ascii());
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), message);
    }
}
