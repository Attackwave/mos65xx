//! Line-level tokenizing for 65xx assembly: comments, labels, operands.
//!
//! A line is `[label:] [mnemonic [operand [, operand]]] [; comment]`.
//! A label is an identifier followed by `:`. Comments start at `;` and run
//! to the end of the line; a `;` inside a double-quoted string does not
//! start a comment.

/// Whether `s` is a symbol name: a letter or `_`, then letters, digits,
/// `_` or `.`.
pub fn is_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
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
/// The label is the identifier before the first `:`; a line whose text up
/// to the first `:` is not an identifier carries no label.
pub fn split_label(line: &str) -> (Option<&str>, &str) {
    let line = line.trim_start();
    match line.split_once(':') {
        Some((name, rest)) if is_ident(name) => (Some(name), rest.trim_start()),
        _ => (None, line),
    }
}

/// Split the operand part of an instruction line on top-level commas.
///
/// Commas inside parentheses do not split (`($12,x)` is one operand), nor
/// does the comma that attaches the index to a closed paren
/// (`($12),y` is one operand, while `bbr0 $12,*+4` splits in two).
pub fn split_operands(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut last: Option<char> = None;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 && last != Some(')') => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        if !c.is_whitespace() {
            last = Some(c);
        }
    }
    out.push(&text[start..]);
    out.into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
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
    fn operands() {
        assert_eq!(split_operands("$12"), vec!["$12"]);
        assert_eq!(split_operands("($12,x)"), vec!["($12,x)"]);
        assert_eq!(split_operands("($12),y"), vec!["($12),y"]);
        assert_eq!(split_operands("$12, *+122"), vec!["$12", "*+122"]);
        assert_eq!(split_operands("a , b"), vec!["a", "b"]);
        assert_eq!(split_operands("$12,,b"), vec!["$12", "b"]);
    }
}
