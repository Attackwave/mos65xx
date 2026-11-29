//! Line-level tokenizing for 65xx assembly: comments, labels, argument
//! lists.
//!
//! A line is `[label:] [mnemonic [operand [, operand]]] [; comment]`.
//! A label is an identifier followed by `:`, or `@` and an identifier for
//! a local label. Comments start at `;` and run to the end of the line; a
//! `;` inside a double-quoted string does not start a comment.

/// Whether `s` is a symbol name: a letter or `_`, then letters, digits,
/// `_` or `.`.
pub fn is_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
}

/// Whether `s` is the name of a local label: `@` and an identifier.
pub fn is_local_name(s: &str) -> bool {
    s.strip_prefix('@').is_some_and(is_ident)
}

/// Strip a trailing `;` comment, honoring double-quoted strings.
pub fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_string = !in_string,
            ';' if !in_string => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Split a comment-free line into `(label, rest)`.
///
/// The label is the identifier or local name before the first `:`; a line
/// whose text up to the first `:` is neither carries no label.
pub fn split_label(line: &str) -> (Option<&str>, &str) {
    let line = line.trim_start();
    match line.split_once(':') {
        Some((name, rest)) if is_ident(name) || is_local_name(name) => {
            (Some(name), rest.trim_start())
        }
        _ => (None, line),
    }
}

/// Whether `s` can name a symbol: an identifier that is not a reserved
/// word. `a` in operand position names the accumulator, and `equ` after a
/// name defines an equate, so a symbol of either name would be ambiguous.
pub fn is_symbol_name(s: &str) -> bool {
    is_ident(s) && !["a", "equ"].iter().any(|r| s.eq_ignore_ascii_case(r))
}

/// Split a comma-separated list into its trimmed fields.
///
/// A comma inside parentheses or inside a double-quoted string does not
/// separate. Empty fields are kept, so the caller can tell `a,,b` from
/// `a,b`; an empty or blank `text` has no fields at all.
pub fn split_args(text: &str) -> Vec<&str> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match c {
            '"' => in_string = !in_string,
            '(' if !in_string => depth += 1,
            ')' if !in_string => depth = depth.saturating_sub(1),
            ',' if !in_string && depth == 0 => {
                out.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(text[start..].trim());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments() {
        assert_eq!(strip_comment("lda #$12 ; load"), "lda #$12 ");
        assert_eq!(strip_comment("dc.b \"a;b\""), "dc.b \"a;b\"");
        assert_eq!(strip_comment("nop ;"), "nop ");
        assert_eq!(strip_comment("rts"), "rts");
    }

    #[test]
    fn labels() {
        assert_eq!(split_label("loop: lda $12"), (Some("loop"), "lda $12"));
        assert_eq!(split_label("  loop: nop"), (Some("loop"), "nop"));
        assert_eq!(split_label("  lda $12"), (None, "lda $12"));
        assert_eq!(split_label("a.b_9:"), (Some("a.b_9"), ""));
        assert_eq!(split_label("@loop: dex"), (Some("@loop"), "dex"));
        for no_label in ["@:", "@@x:", "@1:", "main@loop:", "x@:"] {
            assert_eq!(split_label(no_label), (None, no_label));
        }
        assert_eq!(split_label(":nop"), (None, ":nop"));
        assert_eq!(split_label("9lives: nop"), (None, "9lives: nop"));
        // A quoted colon is not a label.
        assert_eq!(split_label(".byte \":\""), (None, ".byte \":\""));
    }

    #[test]
    fn identifiers() {
        for good in ["a", "_x", "loop1", "a.b_9"] {
            assert!(is_ident(good), "{good}");
        }
        for bad in ["", "1a", ".a", "a$b", "a b", "a:", "\u{e9}"] {
            assert!(!is_ident(bad), "{bad}");
        }
    }

    #[test]
    fn args() {
        assert_eq!(split_args("$12"), ["$12"]);
        assert_eq!(split_args("($12,x)"), ["($12,x)"]);
        assert_eq!(split_args("($12), y"), ["($12)", "y"]);
        assert_eq!(split_args("$12, *+122"), ["$12", "*+122"]);
        assert_eq!(split_args("(1+2), $d020"), ["(1+2)", "$d020"]);
        assert_eq!(split_args(" a , b "), ["a", "b"]);
        assert_eq!(split_args("\"a, b\", c"), ["\"a, b\"", "c"]);
        // Empty fields survive; a blank list has none.
        assert_eq!(split_args("$12,,b"), ["$12", "", "b"]);
        assert_eq!(split_args(", +1"), ["", "+1"]);
        assert_eq!(split_args("x,"), ["x", ""]);
        assert!(split_args("").is_empty());
        assert!(split_args("  ").is_empty());
        // Unbalanced input must not panic.
        assert_eq!(split_args(")),("), ["))", "("]);
    }

    #[test]
    fn symbol_names() {
        assert!(is_symbol_name("loop"));
        assert!(is_symbol_name("ab"));
        for reserved in ["a", "A", "equ", "EQU", "Equ"] {
            assert!(!is_symbol_name(reserved), "{reserved}");
        }
        assert!(is_symbol_name("equal"));
        assert!(!is_symbol_name("1x"));
    }
}
