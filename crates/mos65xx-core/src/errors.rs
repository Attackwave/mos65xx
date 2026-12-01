//! Diagnostics shared by the assembler and its front ends.
//!
//! A diagnostic quotes source text, which is untrusted. Its message is
//! therefore cut to [`MAX_MESSAGE_CHARS`] characters, and control and line
//! separator characters in it are escaped, so that one diagnostic is one
//! line of bounded length on a terminal.

use std::fmt;

/// The most characters a diagnostic message keeps.
pub const MAX_MESSAGE_CHARS: usize = 400;

/// `text` as it can be shown on one line of a terminal: control
/// characters, the Unicode line and paragraph separators and the marks
/// that change the direction of text escaped, and cut after `max`
/// characters with `…` marking the cut.
pub fn printable(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max * 2));
    for (count, c) in text.chars().enumerate() {
        if count == max {
            out.push('…');
            break;
        }
        if c.is_control()
            || matches!(
                c,
                '\u{2028}'
                    | '\u{2029}'
                    | '\u{061C}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
        {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// Severity level for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// A single diagnostic, located by file and 1-based line.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    pub filename: String,
    pub line_no: usize,
}

impl Diagnostic {
    pub fn error(message: impl Into<String>, filename: &str, line_no: usize) -> Self {
        Self {
            severity: Severity::Error,
            message: printable(&message.into(), MAX_MESSAGE_CHARS),
            filename: printable(filename, MAX_MESSAGE_CHARS),
            line_no,
        }
    }

    pub fn warning(message: impl Into<String>, filename: &str, line_no: usize) -> Self {
        Self {
            severity: Severity::Warning,
            ..Self::error(message, filename, line_no)
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(
            f,
            "{}:{}: {severity}: {}",
            self.filename, self.line_no, self.message
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display() {
        let d = Diagnostic::warning("odd", "a.s", 3);
        assert_eq!(d.to_string(), "a.s:3: warning: odd");
        assert_eq!(Diagnostic::error("bad", "a.s", 1).severity, Severity::Error);
    }

    #[test]
    fn messages_are_one_bounded_line() {
        let d = Diagnostic::error("a\u{1b}[31mb\nc\u{2028}d", "x\ry.s", 1);
        assert_eq!(
            d.to_string(),
            "x\\ry.s:1: error: a\\u{1b}[31mb\\nc\\u{2028}d"
        );
        let long = Diagnostic::error("m".repeat(1 << 20), "a.s", 1);
        assert_eq!(long.message.chars().count(), MAX_MESSAGE_CHARS + 1);
        assert!(long.message.ends_with('…'));
        assert_eq!(printable("ab", 2), "ab");
        assert_eq!(printable("abc", 2), "ab…");
        // Marks that reverse the text around them are escaped too.
        assert_eq!(
            printable("a\u{202E}b\u{2066}c", 10),
            "a\\u{202e}b\\u{2066}c"
        );
    }
}
