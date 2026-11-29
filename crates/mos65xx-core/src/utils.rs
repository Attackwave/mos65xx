//! Numeric parsing for 65xx assembly.

/// Parse a number from source text: `$FF` or `0xFF` for hex, `%1010` for
/// binary, plain digits for decimal.
pub fn parse_number(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (digits, radix, what) = if let Some(hex) = s.strip_prefix('$') {
        (hex, 16, "hex")
    } else if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (hex, 16, "hex")
    } else if let Some(bin) = s.strip_prefix('%') {
        (bin, 2, "binary")
    } else {
        (s, 10, "decimal")
    };
    // `from_str_radix` would take a sign; a sign is an operator here.
    if !digits.bytes().all(|b| b.is_ascii_alphanumeric()) || digits.is_empty() {
        return Err(format!("invalid {what} number"));
    }
    i64::from_str_radix(digits, radix).map_err(|e| format!("invalid {what} number: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formats() {
        assert_eq!(parse_number("42"), Ok(42));
        assert_eq!(parse_number("$FF"), Ok(255));
        assert_eq!(parse_number("$0fff0"), Ok(0x0fff0));
        assert_eq!(parse_number("0xff"), Ok(255));
        assert_eq!(parse_number("%1010"), Ok(10));
        assert_eq!(parse_number("$FFFFFFFF"), Ok(0xFFFF_FFFF));
        for bad in ["", "$", "%", "$GG", "%12", "12a", "-1", "$-1", "0x"] {
            assert!(parse_number(bad).is_err(), "{bad:?}");
        }
    }
}
