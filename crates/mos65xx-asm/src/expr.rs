//! Expression parser for operands and directives.
//!
//! Grammar (lowest to highest precedence):
//!
//! ```text
//! expr   := shift (('+' | '-') shift)*
//! shift  := mul (('<<' | '>>') mul)*
//! mul    := unary (('*' | '/' | '%' | '&' | '|' | '^') unary)*
//! unary  := ('-' | '!' | '<' | '>' | '^') unary | primary
//! primary:= number | '*' | '(' expr ')' | ident
//! ```
//!
//! `<`, `>` and `^` in unary position take the low byte, the high byte
//! (bits 8 to 15) and the bank byte (bits 16 to 23) of their operand. They
//! bind like the other unary operators, so `<x+1` is `(<x)+1`.
//!
//! `*` in primary position is the current location counter. Numbers are
//! `$hex`, `0xhex`, `%bin`, `'c'`, or decimal. A name may contain `@`, which
//! is how the assembler writes a local label together with its scope.
//! Evaluation is done against a
//! closure so the assembler decides what a name means (defined symbol,
//! forward reference, or undefined) per pass. Arithmetic is 64-bit; a
//! result that does not fit is an error, never a wrapped value. The caller
//! range-checks the result for its field.

use mos65xx_core::utils::parse_number;

/// The result of looking up an identifier during evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    /// A numeric value.
    Num(i64),
    /// Never defined.
    Undefined,
}

const OVERFLOW: &str = "arithmetic overflow";

/// Nesting limit for parentheses and unary operators. The parser is
/// recursive, so unbounded nesting would overflow the stack.
const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    text: &'a [u8],
    pos: usize,
    pc: Option<u64>,
    depth: usize,
    resolve: &'a dyn Fn(&str) -> Lookup,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn parse(&mut self) -> Result<i64, String> {
        let value = self.expr()?;
        self.skip_ws();
        if self.pos != self.text.len() {
            return Err(self.bad_token());
        }
        Ok(value)
    }

    fn expr(&mut self) -> Result<i64, String> {
        let mut value = self.shift()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    value = value.checked_add(self.shift()?).ok_or(OVERFLOW)?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    value = value.checked_sub(self.shift()?).ok_or(OVERFLOW)?;
                }
                _ => return Ok(value),
            }
        }
    }

    fn shift(&mut self) -> Result<i64, String> {
        let mut value = self.mul()?;
        loop {
            self.skip_ws();
            let left = if self.text[self.pos..].starts_with(b"<<") {
                true
            } else if self.text[self.pos..].starts_with(b">>") {
                false
            } else {
                return Ok(value);
            };
            self.pos += 2;
            let count = self.mul()?;
            if !(0..64).contains(&count) {
                return Err(format!("shift count out of range: {count}"));
            }
            value = if left {
                // There is no checked shift of the value itself: test that
                // no bit was lost.
                let shifted = value << count;
                if shifted >> count != value {
                    return Err(OVERFLOW.into());
                }
                shifted
            } else {
                value >> count
            };
        }
    }

    fn mul(&mut self) -> Result<i64, String> {
        let mut value = self.unary()?;
        loop {
            self.skip_ws();
            let Some(op @ (b'*' | b'/' | b'%' | b'&' | b'|' | b'^')) = self.peek() else {
                return Ok(value);
            };
            self.pos += 1;
            let rhs = self.unary()?;
            value = match op {
                b'*' => value.checked_mul(rhs).ok_or(OVERFLOW)?,
                b'/' | b'%' if rhs == 0 => return Err("division by zero".into()),
                b'/' => value.checked_div(rhs).ok_or(OVERFLOW)?,
                b'%' => value.checked_rem(rhs).ok_or(OVERFLOW)?,
                b'&' => value & rhs,
                b'|' => value | rhs,
                _ => value ^ rhs,
            };
        }
    }

    fn unary(&mut self) -> Result<i64, String> {
        self.skip_ws();
        let Some(op @ (b'-' | b'!' | b'<' | b'>' | b'^')) = self.peek() else {
            return self.primary();
        };
        self.pos += 1;
        let value = self.nested(Self::unary)?;
        match op {
            b'-' => value.checked_neg().ok_or_else(|| OVERFLOW.into()),
            b'!' => Ok((value == 0) as i64),
            b'<' => Ok(value & 0xFF),
            b'>' => Ok((value >> 8) & 0xFF),
            _ => Ok((value >> 16) & 0xFF),
        }
    }

    /// Run a recursive rule one nesting level down.
    fn nested(&mut self, rule: fn(&mut Self) -> Result<i64, String>) -> Result<i64, String> {
        if self.depth == MAX_DEPTH {
            return Err(format!("expression nested deeper than {MAX_DEPTH} levels"));
        }
        self.depth += 1;
        let value = rule(self);
        self.depth -= 1;
        value
    }

    fn primary(&mut self) -> Result<i64, String> {
        match self.peek() {
            None => Err("unexpected end of expression".into()),
            Some(b'(') => {
                self.pos += 1;
                let value = self.nested(Self::expr)?;
                self.skip_ws();
                if self.peek() != Some(b')') {
                    return Err("missing ')'".into());
                }
                self.pos += 1;
                Ok(value)
            }
            Some(b'*') => {
                self.pos += 1;
                self.pc
                    .map(|pc| pc as i64)
                    .ok_or_else(|| "the location counter `*` is not available here".to_string())
            }
            Some(b'\'') => match self.text[self.pos..] {
                [_, c, b'\'', ..] => {
                    self.pos += 3;
                    Ok(c as i64)
                }
                _ => Err("malformed character literal".into()),
            },
            Some(first) => {
                // A leading `%` or `$` can only be a radix prefix here; in
                // operator position `%` is the remainder.
                let start = self.pos;
                if matches!(first, b'%' | b'$') {
                    self.pos += 1;
                }
                while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'@'))
                {
                    self.pos += 1;
                }
                // Only ASCII bytes were consumed, so this is valid UTF-8.
                let token = std::str::from_utf8(&self.text[start..self.pos]).unwrap_or_default();
                if token.is_empty() {
                    return Err(self.bad_token());
                }
                if matches!(first, b'%' | b'$' | b'0'..=b'9') {
                    parse_number(token).map_err(|e| format!("{e}: `{token}`"))
                } else {
                    match (self.resolve)(token) {
                        Lookup::Num(v) => Ok(v),
                        Lookup::Undefined => Err(format!("undefined symbol `{token}`")),
                    }
                }
            }
        }
    }

    fn bad_token(&self) -> String {
        let rest = String::from_utf8_lossy(&self.text[self.pos..]);
        match rest.chars().next() {
            Some(c) => format!("unexpected `{c}`"),
            None => "unexpected end of expression".into(),
        }
    }
}

/// Evaluate `text`. `pc` is the value of the location counter `*`, or
/// `None` where there is none (equates, conditions); `resolve` answers
/// identifier lookups.
pub fn eval_expr(
    text: &str,
    pc: Option<u64>,
    resolve: &dyn Fn(&str) -> Lookup,
) -> Result<i64, String> {
    Parser {
        text: text.as_bytes(),
        pos: 0,
        pc,
        depth: 0,
        resolve,
    }
    .parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(text: &str) -> Result<i64, String> {
        eval_expr(text, Some(0x100), &|n| match n {
            "X" => Lookup::Num(3),
            _ => Lookup::Undefined,
        })
    }

    fn ev(text: &str) -> i64 {
        eval(text).unwrap()
    }

    #[test]
    fn precedence_and_operators() {
        assert_eq!(ev("1+2*3"), 7);
        assert_eq!(ev("(1+2)*3"), 9);
        assert_eq!(ev("1<<4"), 16);
        assert_eq!(ev("16>>2"), 4);
        assert_eq!(ev("-5+2"), -3);
        assert_eq!(ev("!0"), 1);
        assert_eq!(ev("!5"), 0);
        assert_eq!(ev("$10&$0F"), 0);
        assert_eq!(ev("$10|$0F"), 31);
        assert_eq!(ev("$10^$0F"), 31);
        assert_eq!(ev("7%3"), 1);
        assert_eq!(ev("7/2"), 3);
    }

    #[test]
    fn byte_operators() {
        assert_eq!(ev("<$1234"), 0x34);
        assert_eq!(ev(">$1234"), 0x12);
        assert_eq!(ev("> $123456"), 0x34);
        assert_eq!(ev("<-1"), 0xFF);
        assert_eq!(ev(">-1"), 0xFF);
        // They bind tighter than any binary operator.
        assert_eq!(ev("<$12FF+1"), 0x100);
        assert_eq!(ev("<($12FF+1)"), 0);
        assert_eq!(ev(">$1234<<8"), 0x1200);
        assert_eq!(ev("1+<$1234"), 0x35);
        assert_eq!(ev("<>$1234"), 0x12);
        assert_eq!(ev("^$123456"), 0x12);
        assert_eq!(ev("^$1234"), 0);
        assert_eq!(ev("^-1"), 0xFF);
        // In operator position `^` stays the exclusive or.
        assert_eq!(ev("$10^^$340000"), 0x24);
        assert_eq!(ev("<<$1234"), 0x34);
        // In operator position they are not comparisons.
        assert!(eval("1 < 2").is_err());
        assert!(eval("1 > 2").is_err());
        assert!(eval("<").is_err());
    }

    #[test]
    fn names_may_carry_a_scope() {
        let eval = |text| {
            eval_expr(text, None, &|n| match n {
                "main@loop" => Lookup::Num(7),
                "@top" => Lookup::Num(9),
                _ => Lookup::Undefined,
            })
        };
        assert_eq!(eval("main@loop+1"), Ok(8));
        assert_eq!(eval("<@top"), Ok(9));
        assert!(eval("@").unwrap_err().contains("undefined symbol `@`"));
        assert!(eval("12@3").is_err());
    }

    #[test]
    fn literals() {
        assert_eq!(ev("$ff"), 255);
        assert_eq!(ev("0xff"), 255);
        assert_eq!(ev("%1010"), 10);
        assert_eq!(ev("7 % %11"), 1);
        assert_eq!(ev("'*'"), 42);
        assert_eq!(ev("' '"), 32);
        assert_eq!(ev("$FFFFFFFF"), 0xFFFF_FFFF);
        for bad in ["'ab'", "'", "$", "%", "12a", "1 2", "", "#1", "1 +"] {
            assert!(eval(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pc_and_symbols() {
        assert_eq!(ev("*+122"), 0x100 + 122);
        assert_eq!(ev("X*2"), 6);
        assert_eq!(ev("* * 2"), 0x200);
        assert!(eval("nope").unwrap_err().contains("undefined symbol"));
        let no_pc = eval_expr("*+1", None, &|_| Lookup::Undefined);
        assert!(no_pc.unwrap_err().contains("location counter"));
        assert_eq!(eval_expr("2*3", None, &|_| Lookup::Undefined), Ok(6));
    }

    #[test]
    fn hostile_input_is_an_error_not_a_crash() {
        assert_eq!(ev("1<<62"), 1 << 62);
        assert_eq!(ev("-(1<<62)-(1<<62)"), i64::MIN);
        for overflow in [
            "1<<63",
            "3<<62",
            "$7FFFFFFFFFFFFFFF + 1",
            "0 - $7FFFFFFFFFFFFFFF - 2",
            "$4000000000000000 * 4",
            "-(0 - $7FFFFFFFFFFFFFFF - 1)",
            "(0 - $7FFFFFFFFFFFFFFF - 1) / -1",
            "(0 - $7FFFFFFFFFFFFFFF - 1) % -1",
        ] {
            assert_eq!(eval(overflow), Err(OVERFLOW.to_string()), "{overflow}");
        }
        assert!(eval("1<<64").is_err());
        assert!(eval("1>>-1").is_err());
        assert!(eval("1/0").is_err());
        assert!(eval("1%0").is_err());
        assert!(eval(&format!("{}1", "-".repeat(100_000))).is_err());
        assert!(eval(&format!("{}1", "(".repeat(100_000))).is_err());
        assert!(eval("\u{e9}").is_err());
    }
}
