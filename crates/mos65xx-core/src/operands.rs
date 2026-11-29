//! Operand form for 65xx instructions.
//!
//! 65xx operands are short enough that the parser keeps them as raw text
//! and the encoder validates the shape against the instruction's
//! addressing mode (e.g. `ZeropageX` requires `expr,X`). The one
//! structural distinction the parser *does* make is `#expr`, because
//! immediate and non-immediate operands are mutually exclusive per
//! opcode and there is no other place to detect a bare-number mistake.

/// One instruction operand, as written in source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    /// Bare expression: an address, a branch target, or `a`.
    Expr(String),
    /// Immediate: `#expression`.
    Immediate(String),
}

impl Operand {
    /// The inner expression text (without the `#`).
    pub fn text(&self) -> &str {
        match self {
            Operand::Expr(t) | Operand::Immediate(t) => t,
        }
    }

    pub fn is_immediate(&self) -> bool {
        matches!(self, Operand::Immediate(_))
    }
}

/// Parse a single operand token. Whitespace around a `#` prefix is
/// tolerated (`# $12`).
pub fn parse_operand(text: &str) -> Operand {
    let text = text.trim();
    match text.strip_prefix('#').map(str::trim) {
        Some(inner) if !inner.is_empty() => Operand::Immediate(inner.to_string()),
        _ => Operand::Expr(text.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        assert_eq!(parse_operand("$12"), Operand::Expr("$12".into()));
        assert_eq!(parse_operand("#$12"), Operand::Immediate("$12".into()));
        assert_eq!(parse_operand("# $12"), Operand::Immediate("$12".into()));
        assert_eq!(parse_operand("label"), Operand::Expr("label".into()));
        assert_eq!(parse_operand("($12,x)"), Operand::Expr("($12,x)".into()));
    }
}
