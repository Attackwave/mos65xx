//! Diagnostics shared by the assembler and its front ends.

use std::fmt;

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
            message: message.into(),
            filename: filename.to_string(),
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
}
