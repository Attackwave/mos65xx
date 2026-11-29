//! Instruction encoding: map a mnemonic and its operand text to an opcode
//! and operand bytes for a given CPU level.
//!
//! Two functions, one per assembler pass:
//!
//! * [`plan_instruction`] chooses the addressing mode and canonical opcode
//!   (pass 1, address layout).
//! * [`encode_instruction`] emits the bytes of a planned instruction
//!   (pass 2) and validates every operand value against the planned mode.
//!
//! # Operand forms
//!
//! | Text | Meaning |
//! |------|---------|
//! | (none) | implied, or the accumulator where the mnemonic has that form |
//! | `a` | the accumulator |
//! | `#expr` | immediate |
//! | `expr` | zero-page or absolute address; the target of a branch |
//! | `expr,x` / `expr,y` | indexed |
//! | `(expr,x)` | indexed-indirect, or `JMP (abs,x)` |
//! | `(expr),y` | indirect-indexed |
//! | `(expr)` | zero-page indirect, or `JMP (abs)` |
//! | `expr, expr` | `BBRn`/`BBSn`: zero-page address and branch target |
//!
//! Blanks around commas and parentheses do not matter. An operand counts as
//! parenthesized only when its first parenthesis closes at its last
//! character, so `(2)+(3)` is an expression.
//!
//! # Zero page or absolute
//!
//! An address is zero-page when its value is known in pass 1 and below 256
//! and the mnemonic has a zero-page form; otherwise it is absolute. A
//! forward reference is therefore always absolute: its value is not known
//! when the layout is fixed, and the absolute form holds any address.
//!
//! # Canonical opcode
//!
//! Where one `(mnemonic, mode)` maps to several opcode slots (the 6502X
//! level has several `NOP` and `JAM` slots),
//! [`mos65xx_core::opcodes::canonical_opcode`] picks the one to emit. The
//! disassembler prints the other slots as data, so that reassembling its
//! output stays byte-exact.

use std::cell::Cell;
use std::collections::HashMap;

use mos65xx_core::cpu::Cpu;
use mos65xx_core::opcodes::{Mode, canonical_opcode};
use mos65xx_core::tokens::split_args;

use crate::expr::{Lookup, eval_expr};

/// Resolves one identifier against a symbol table. `lenient` turns unknown
/// names into zero (pass 1 layout) instead of an error and records it in
/// [`SymResolver::assumed`], so the caller knows the value is not settled.
pub struct SymResolver<'a> {
    pub table: &'a HashMap<String, i64>,
    pub lenient: bool,
    /// Location counter of the instruction being assembled: the value of `*`.
    pub pc: u32,
    /// Set when an unresolved name was assumed to be zero.
    pub assumed: Cell<bool>,
}

impl<'a> SymResolver<'a> {
    pub fn new(table: &'a HashMap<String, i64>, lenient: bool, pc: u32) -> Self {
        Self {
            table,
            lenient,
            pc,
            assumed: Cell::new(false),
        }
    }

    /// Resolve one identifier (the `eval_expr` callback for a pass).
    pub fn call(&self, name: &str) -> Lookup {
        if let Some(v) = self.table.get(name) {
            Lookup::Num(*v)
        } else if self.lenient {
            self.assumed.set(true);
            Lookup::Num(0)
        } else {
            Lookup::Undefined
        }
    }
}

/// The syntactic shape of an operand, with the expression text inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape<'a> {
    /// No operand at all.
    None,
    /// `a`.
    Accumulator,
    /// `#expr`.
    Immediate(&'a str),
    /// `(expr,x)`.
    ParenX(&'a str),
    /// `(expr),y`.
    ParenY(&'a str),
    /// `(expr)`.
    Paren(&'a str),
    /// `expr,x`.
    IndexX(&'a str),
    /// `expr,y`.
    IndexY(&'a str),
    /// `expr`.
    Bare(&'a str),
}

impl<'a> Shape<'a> {
    fn expr(self) -> Option<&'a str> {
        match self {
            Shape::None | Shape::Accumulator => None,
            Shape::Immediate(e)
            | Shape::ParenX(e)
            | Shape::ParenY(e)
            | Shape::Paren(e)
            | Shape::IndexX(e)
            | Shape::IndexY(e)
            | Shape::Bare(e) => Some(e),
        }
    }
}

/// The mode an instruction was planned for, with its canonical opcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub mode: Mode,
    pub opcode: u8,
    /// Total instruction length in bytes.
    pub len: u8,
}

/// Error message for a failed plan/encode; the assembler attaches the line.
pub type EncodeError = String;

const ALL_MODES: [Mode; 16] = [
    Mode::Implied,
    Mode::Accumulator,
    Mode::Immediate,
    Mode::Zeropage,
    Mode::ZeropageX,
    Mode::ZeropageY,
    Mode::Absolute,
    Mode::AbsoluteX,
    Mode::AbsoluteY,
    Mode::IndexedIndirect,
    Mode::IndirectIndexed,
    Mode::ZeropageIndirect,
    Mode::Indirect,
    Mode::IndirectX,
    Mode::Relative,
    Mode::BitBranch,
];

fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Implied => "implied",
        Mode::Accumulator => "accumulator",
        Mode::Immediate => "immediate",
        Mode::Zeropage => "zero-page",
        Mode::ZeropageX => "zero-page,X",
        Mode::ZeropageY => "zero-page,Y",
        Mode::Absolute => "absolute",
        Mode::AbsoluteX => "absolute,X",
        Mode::AbsoluteY => "absolute,Y",
        Mode::IndexedIndirect => "indexed-indirect",
        Mode::IndirectIndexed => "indirect-indexed",
        Mode::ZeropageIndirect => "zero-page indirect",
        Mode::Indirect => "absolute indirect",
        Mode::IndirectX => "absolute indirect,X",
        Mode::Relative => "relative",
        Mode::BitBranch => "bit-branch",
    }
}

/// All modes `mnemonic` is available in on `cpu`, with their canonical
/// opcode.
///
/// This scans the opcode table once per mode, on every instruction. That
/// costs about 10 microseconds, which a program limited to 64K bytes cannot
/// turn into more than a fraction of a second; a per-CPU lookup map built
/// once would remove it if it ever matters.
pub fn modes_for(cpu: Cpu, mnemonic: &str) -> HashMap<Mode, u8> {
    ALL_MODES
        .iter()
        .filter_map(|&m| canonical_opcode(cpu, mnemonic, m).map(|op| (m, op)))
        .collect()
}

fn no_such_mode(mnemonic: &str, wanted: Mode, modes: &HashMap<Mode, u8>) -> EncodeError {
    let have: Vec<&'static str> = ALL_MODES
        .iter()
        .filter(|m| modes.contains_key(*m))
        .map(|m| mode_name(*m))
        .collect();
    format!(
        "{mnemonic}: no {} form; available: {}",
        mode_name(wanted),
        have.join(", ")
    )
}

/// The inside of `text` if it is wrapped in one pair of parentheses, that
/// is, if its opening parenthesis closes at its last character.
fn enclosed(text: &str) -> Option<&str> {
    let inner = text.strip_prefix('(')?.strip_suffix(')')?;
    let mut depth = 0usize;
    for c in inner.chars() {
        match c {
            '(' => depth += 1,
            // The first parenthesis closed before the end.
            ')' if depth == 0 => return None,
            ')' => depth -= 1,
            _ => {}
        }
    }
    (depth == 0).then_some(inner.trim())
}

/// The index register a field names, if it is one.
fn index_of(field: &str) -> Option<char> {
    match field {
        "x" | "X" => Some('x'),
        "y" | "Y" => Some('y'),
        _ => None,
    }
}

/// The expression inside a pair of parentheses and whether an `,x`
/// follows it there.
fn inside(inner: &str) -> Option<(&str, bool)> {
    match split_args(inner).as_slice() {
        [expr] if !expr.is_empty() => Some((expr, false)),
        [expr, index] if !expr.is_empty() && index_of(index) == Some('x') => Some((expr, true)),
        _ => None,
    }
}

/// Classify the operand text of an instruction that is not a bit branch.
fn shape_of(text: &str) -> Result<Shape<'_>, EncodeError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Shape::None);
    }
    if text.eq_ignore_ascii_case("a") {
        return Ok(Shape::Accumulator);
    }
    let fields = split_args(text);
    if fields.iter().any(|f| f.is_empty()) {
        return Err("empty operand".into());
    }
    if let Some(expr) = text.strip_prefix('#') {
        let expr = expr.trim();
        return if fields.len() == 1 && !expr.is_empty() {
            Ok(Shape::Immediate(expr))
        } else {
            Err(format!("`{text}` is not an immediate operand"))
        };
    }
    let shape = match fields.as_slice() {
        [one] => match enclosed(one) {
            Some(inner) => match inside(inner) {
                Some((expr, true)) => Some(Shape::ParenX(expr)),
                Some((expr, false)) => Some(Shape::Paren(expr)),
                None => None,
            },
            None => Some(Shape::Bare(one)),
        },
        [base, index] => match (enclosed(base), index_of(index)) {
            (None, Some('x')) => Some(Shape::IndexX(base)),
            (None, Some(_)) => Some(Shape::IndexY(base)),
            // `(expr),y` exists; `(expr),x` and `(expr,x),y` do not.
            (Some(inner), Some('y')) => match inside(inner) {
                Some((expr, false)) => Some(Shape::ParenY(expr)),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    shape.ok_or_else(|| format!("`{text}` is not an operand form"))
}

/// The two operands of a bit branch: zero-page address and branch target.
fn bit_branch_operands<'a>(
    mnemonic: &str,
    text: &'a str,
) -> Result<(&'a str, &'a str), EncodeError> {
    match split_args(text).as_slice() {
        [zp, target]
            if !zp.is_empty()
                && !target.is_empty()
                && !zp.starts_with('#')
                && !target.starts_with('#') =>
        {
            Ok((zp, target))
        }
        _ => Err(format!(
            "{mnemonic}: takes a zero-page address and a branch target"
        )),
    }
}

/// Pick the mode for one operand against the available modes. `value` is
/// `None` when the expression names a forward reference.
fn choose_mode(
    mnemonic: &str,
    shape: Shape<'_>,
    value: Option<i64>,
    modes: &HashMap<Mode, u8>,
) -> Result<Mode, EncodeError> {
    let has = |m: Mode| modes.contains_key(&m);
    let pick = |m: Mode| -> Result<Mode, EncodeError> {
        if has(m) {
            Ok(m)
        } else {
            Err(no_such_mode(mnemonic, m, modes))
        }
    };
    // The zero-page form needs a value known to fit; anything else,
    // forward references included, takes the absolute form. A mnemonic
    // with only one of the two forms gets that one, and pass 2 rejects a
    // value that does not fit it.
    let by_size = |zp: Mode, abs: Mode| -> Result<Mode, EncodeError> {
        let fits = value.is_some_and(|v| (0..256).contains(&v));
        if has(zp) && (fits || !has(abs)) {
            Ok(zp)
        } else {
            pick(abs)
        }
    };
    match shape {
        // `asl` alone means `asl a`.
        Shape::None if has(Mode::Accumulator) => Ok(Mode::Accumulator),
        Shape::None => pick(Mode::Implied),
        Shape::Accumulator => pick(Mode::Accumulator),
        Shape::Immediate(_) => pick(Mode::Immediate),
        // `jmp ($zzzz,x)` takes a 16-bit vector; every other mnemonic an
        // 8-bit zero-page base.
        Shape::ParenX(_) if has(Mode::IndirectX) => Ok(Mode::IndirectX),
        Shape::ParenX(_) => pick(Mode::IndexedIndirect),
        Shape::ParenY(_) => pick(Mode::IndirectIndexed),
        Shape::Paren(_) if has(Mode::ZeropageIndirect) => Ok(Mode::ZeropageIndirect),
        Shape::Paren(_) => pick(Mode::Indirect),
        Shape::IndexX(_) => by_size(Mode::ZeropageX, Mode::AbsoluteX),
        Shape::IndexY(_) => by_size(Mode::ZeropageY, Mode::AbsoluteY),
        // A branch mnemonic has no other form: the address is its target.
        Shape::Bare(_) if has(Mode::Relative) => Ok(Mode::Relative),
        Shape::Bare(_) => by_size(Mode::Zeropage, Mode::Absolute),
    }
}

/// Evaluate one operand expression; `None` when it names a forward
/// reference (pass 1 only).
fn eval_op(text: &str, res: &SymResolver<'_>) -> Result<Option<i64>, EncodeError> {
    res.assumed.set(false);
    let value = eval_expr(text, Some(u64::from(res.pc)), &|name| res.call(name));
    if res.assumed.get() {
        // The placeholder value of a forward reference can make the
        // arithmetic fail (`100/label`) although the real value will not.
        // Pass 2 evaluates again and reports what is really wrong.
        return Ok(None);
    }
    value
        .map(Some)
        .map_err(|e| format!("bad expression `{text}`: {e}"))
}

/// Pass 1: choose the mode and canonical opcode for an instruction.
/// `operands` is everything after the mnemonic, comment excluded.
pub fn plan_instruction(
    cpu: Cpu,
    mnemonic: &str,
    operands: &str,
    res: &SymResolver<'_>,
) -> Result<Plan, EncodeError> {
    let modes = modes_for(cpu, mnemonic);
    if modes.is_empty() {
        return Err(format!(
            "unknown instruction `{mnemonic}` on the {cpu} (see `--cpu` / `.setcpu`)"
        ));
    }
    let mode = if modes.contains_key(&Mode::BitBranch) {
        // Report malformed expressions now; the values are pass 2's.
        let (zp, target) = bit_branch_operands(mnemonic, operands)?;
        eval_op(zp, res)?;
        eval_op(target, res)?;
        Mode::BitBranch
    } else {
        let shape = shape_of(operands).map_err(|e| format!("{mnemonic}: {e}"))?;
        let value = match shape.expr() {
            Some(expr) => eval_op(expr, res)?,
            None => None,
        };
        choose_mode(mnemonic, shape, value, &modes)?
    };
    Ok(Plan {
        mode,
        opcode: modes[&mode],
        len: mode.len(),
    })
}

fn eval_settled(text: &str, res: &SymResolver<'_>) -> Result<i64, EncodeError> {
    eval_op(text, res)?.ok_or_else(|| format!("`{text}` has no settled value"))
}

/// The 8-bit value of an operand; `what` names it in the range error.
fn operand_u8(
    mnemonic: &str,
    what: &str,
    text: &str,
    res: &SymResolver<'_>,
) -> Result<u8, EncodeError> {
    let v = eval_settled(text, res)?;
    u8::try_from(v).map_err(|_| format!("{mnemonic}: {what} operand out of range: {v} (0..=255)"))
}

/// Displacement from the end of the instruction at `pc` to the target.
///
/// The program counter is 16 bits wide and wraps, so a branch at `$0000`
/// reaches `$FFFF` with displacement -3. A target given as an address
/// (`0..=$FFFF`) may therefore lie one address space away; any other
/// target has to be within reach as written.
fn branch_offset(
    mnemonic: &str,
    text: &str,
    pc: u32,
    len: u8,
    res: &SymResolver<'_>,
) -> Result<u8, EncodeError> {
    let target = eval_settled(text, res)?;
    let next = i64::from(pc) + i64::from(len);
    let direct = target.checked_sub(next);
    let around = [0x1_0000, -0x1_0000]
        .into_iter()
        .filter(|_| (0..=0xFFFF).contains(&target))
        .map(|wrap| direct.map(|d| d + wrap));
    std::iter::once(direct)
        .chain(around)
        .flatten()
        .find_map(|d| i8::try_from(d).ok())
        .map(|d| d as u8)
        .ok_or_else(|| {
            format!("{mnemonic}: branch target {target} is out of range (-128..=127 bytes)")
        })
}

/// Pass 2: emit the bytes of a planned instruction, validating operand
/// values against the planned mode. `operands` must be the text the plan
/// was made from.
pub fn encode_instruction(
    mnemonic: &str,
    plan: &Plan,
    operands: &str,
    pc: u32,
    res: &SymResolver<'_>,
) -> Result<Vec<u8>, EncodeError> {
    let mut out = vec![plan.opcode];
    if plan.mode == Mode::BitBranch {
        let (zp, target) = bit_branch_operands(mnemonic, operands)?;
        out.push(operand_u8(mnemonic, "zero-page", zp, res)?);
        out.push(branch_offset(mnemonic, target, pc, plan.len, res)?);
        return Ok(out);
    }
    let expr = shape_of(operands)
        .map_err(|e| format!("{mnemonic}: {e}"))?
        .expr();
    let need = || expr.ok_or_else(|| format!("{mnemonic}: missing operand"));
    match plan.mode {
        Mode::Implied | Mode::Accumulator | Mode::BitBranch => {}
        Mode::Immediate => out.push(operand_u8(mnemonic, "immediate", need()?, res)?),
        Mode::Zeropage
        | Mode::ZeropageX
        | Mode::ZeropageY
        | Mode::IndexedIndirect
        | Mode::IndirectIndexed
        | Mode::ZeropageIndirect => out.push(operand_u8(mnemonic, "zero-page", need()?, res)?),
        Mode::Absolute | Mode::AbsoluteX | Mode::AbsoluteY | Mode::Indirect | Mode::IndirectX => {
            let v = eval_settled(need()?, res)?;
            let word = u16::try_from(v)
                .map_err(|_| format!("{mnemonic}: address out of range: {v} (0..=65535)"))?;
            out.extend_from_slice(&word.to_le_bytes());
        }
        Mode::Relative => out.push(branch_offset(mnemonic, need()?, pc, plan.len, res)?),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assemble_at(
        cpu: Cpu,
        text: &str,
        table: &HashMap<String, i64>,
        pc: u32,
    ) -> Result<Vec<u8>, String> {
        let (mnemonic, operands) = text.split_once(' ').unwrap_or((text, ""));
        let res = SymResolver::new(table, false, pc);
        let plan = plan_instruction(cpu, mnemonic, operands, &res)?;
        let bytes = encode_instruction(mnemonic, &plan, operands, pc, &res)?;
        assert_eq!(bytes.len(), usize::from(plan.len), "{text}");
        Ok(bytes)
    }

    fn asm(cpu: Cpu, text: &str) -> Result<Vec<u8>, String> {
        assemble_at(cpu, text, &HashMap::new(), 0)
    }

    #[test]
    fn basic_forms() {
        let ok = |text: &str| asm(Cpu::M6502, text).unwrap();
        assert_eq!(ok("brk"), [0x00]);
        assert_eq!(ok("sei"), [0x78]);
        assert_eq!(ok("lda #$12"), [0xA9, 0x12]);
        assert_eq!(ok("lda $12"), [0xA5, 0x12]);
        assert_eq!(ok("lda $3456"), [0xAD, 0x56, 0x34]);
        assert_eq!(ok("ora ($12,x)"), [0x01, 0x12]);
        assert_eq!(ok("lda ($12),y"), [0xB1, 0x12]);
        assert_eq!(ok("ldx $12,y"), [0xB6, 0x12]);
        assert_eq!(ok("sta $12,x"), [0x95, 0x12]);
        assert_eq!(ok("sta $3456,y"), [0x99, 0x56, 0x34]);
        assert_eq!(ok("jmp ($3456)"), [0x6C, 0x56, 0x34]);
        assert_eq!(ok("asl a"), [0x0A]);
        assert_eq!(ok("asl A"), [0x0A]);
        assert_eq!(ok("asl"), [0x0A]);
        let c02 = |text: &str| asm(Cpu::M65C02, text).unwrap();
        assert_eq!(c02("tsb $12"), [0x04, 0x12]);
        assert_eq!(c02("lda ($12)"), [0xB2, 0x12]);
        assert_eq!(c02("jmp ($3456,x)"), [0x7C, 0x56, 0x34]);
        assert_eq!(c02("inc a"), [0x1A]);
        assert_eq!(c02("inc"), [0x1A]);
        // 2-byte branch at *+122 encodes 0x78 (offset 120)
        assert_eq!(c02("bra *+122"), [0x80, 0x78]);
    }

    #[test]
    fn blanks_do_not_matter() {
        let ok = |text: &str| asm(Cpu::M65C02, text).unwrap();
        for text in [
            "lda ($12),y",
            "lda ($12), y",
            "lda ( $12 ) ,\tY",
            "lda  ($12),y ",
        ] {
            assert_eq!(ok(text), [0xB1, 0x12], "{text}");
        }
        for text in ["lda ($12,x)", "lda ($12, x)", "lda ( $12 , X )"] {
            assert_eq!(ok(text), [0xA1, 0x12], "{text}");
        }
        for text in ["lda $12,x", "lda $12, x", "lda $12 , X"] {
            assert_eq!(ok(text), [0xB5, 0x12], "{text}");
        }
        assert_eq!(ok("lda # $12"), [0xA9, 0x12]);
        assert_eq!(ok("bbr0 $12 , *+3"), [0x0F, 0x12, 0x00]);
    }

    #[test]
    fn parentheses_that_only_group() {
        let ok = |text: &str| asm(Cpu::M6502, text).unwrap();
        assert_eq!(ok("lda (2)+(3)"), [0xA5, 0x05]);
        assert_eq!(ok("lda (1+1)*(2),y"), [0xB9, 0x04, 0x00]);
        assert_eq!(ok("jmp ($12<<8)|($34)"), [0x4C, 0x34, 0x12]);
        assert_eq!(ok("lda #(1+2)*3"), [0xA9, 0x09]);
        assert_eq!(ok("lda ((2)+(3)),y"), [0xB1, 0x05]);
    }

    #[test]
    fn operand_forms_that_do_not_exist() {
        for text in [
            // The index of an indirect operand: x inside, y outside.
            "lda ($12),x",
            "sta ($12),X",
            "lda ($12,y)",
            "lda ($12,x),y",
            "lda ($12,x),x",
            // Empty and surplus operands.
            "sta ,x",
            "lda $12,,x",
            "lda $12,",
            "nop ,",
            "lda $1,$2",
            "lda $1,x,y",
            "lda #",
            "lda #1,x",
            "lda ()",
            "lda (,x)",
            // The accumulator where there is no such form.
            "rts a",
            "clc a",
            "lda a",
            "bne a",
        ] {
            assert!(asm(Cpu::M65C02, text).is_err(), "{text}");
        }
        // `inc a` is a 65C02 form; the message says so on the 6502.
        let e = asm(Cpu::M6502, "inc a").unwrap_err();
        assert!(e.contains("no accumulator form"), "{e}");
        // `jmp (abs,x)` is the only (expr,x) with a 16-bit base.
        assert!(asm(Cpu::M6502, "jmp ($1234,x)").is_err());
        assert!(asm(Cpu::M65C02, "jmp ($1234),x").is_err());
    }

    #[test]
    fn bit_branches() {
        let table: HashMap<String, i64> = [("x".to_string(), 3), ("zp".to_string(), 0x10)]
            .into_iter()
            .collect();
        let ok = |text: &str| assemble_at(Cpu::M65C02, text, &table, 0).unwrap();
        // 3-byte instruction: offset = 122 - 3 = 119
        assert_eq!(ok("bbr0 $12,*+122"), [0x0F, 0x12, 0x77]);
        // Both operands are plain expressions: a label may be called `x`,
        // and a parenthesized first operand ends at its comma.
        assert_eq!(ok("bbr0 $12, x"), [0x0F, 0x12, 0x00]);
        assert_eq!(ok("bbs7 (zp+1), *+3"), [0xFF, 0x11, 0x00]);
        assert_eq!(ok("bbs7 1+(2), *+3"), [0xFF, 0x03, 0x00]);
        for text in [
            "bbr0 #$12, *+3",
            "bbr0 $12, #*+3",
            "bbr0 $12",
            "bbr0",
            "bbr0 $12, *+3, 1",
            "bbr0 , *+3",
            "bbr0 $100, *+3",
        ] {
            assert!(assemble_at(Cpu::M65C02, text, &table, 0).is_err(), "{text}");
        }
    }

    #[test]
    fn size_selection() {
        let t: HashMap<String, i64> = [("zp".to_string(), 0x12), ("far".to_string(), 0x1234)]
            .into_iter()
            .collect();
        let ok = |text: &str| assemble_at(Cpu::M6502, text, &t, 0).unwrap();
        assert_eq!(ok("lda zp"), [0xA5, 0x12]);
        assert_eq!(ok("lda far"), [0xAD, 0x34, 0x12]);
        assert_eq!(ok("lda zp,x"), [0xB5, 0x12]);
        assert_eq!(ok("lda far,x"), [0xBD, 0x34, 0x12]);
        // No zero-page,Y form of LDA/STA: a small address is still valid.
        assert_eq!(ok("lda zp,y"), [0xB9, 0x12, 0x00]);
        assert_eq!(ok("sta $12,y"), [0x99, 0x12, 0x00]);
        assert_eq!(ok("ldx zp,y"), [0xB6, 0x12]);
        // No zero-page form of JMP/JSR.
        assert_eq!(ok("jmp zp"), [0x4C, 0x12, 0x00]);
        assert_eq!(ok("jmp (zp)"), [0x6C, 0x12, 0x00]);
    }

    #[test]
    fn forward_references_are_absolute() {
        let empty: HashMap<String, i64> = HashMap::new();
        let plan = |text: &str| {
            let (mnemonic, operands) = text.split_once(' ').unwrap();
            let res = SymResolver::new(&empty, true, 0);
            plan_instruction(Cpu::M65C02, mnemonic, operands, &res).unwrap()
        };
        assert_eq!(plan("lda L").mode, Mode::Absolute);
        assert_eq!(plan("lda L,x").mode, Mode::AbsoluteX);
        assert_eq!(plan("ldx L,y").mode, Mode::AbsoluteY);
        assert_eq!(plan("bne L").mode, Mode::Relative);
        // Zero-page is the only form these have; pass 2 checks the value.
        assert_eq!(plan("rmb0 L").mode, Mode::Zeropage);
        assert_eq!(plan("lda (L),y").mode, Mode::IndirectIndexed);
        // Arithmetic on the placeholder must not fail the plan.
        assert_eq!(plan("lda #100/L").mode, Mode::Immediate);
        assert_eq!(plan("lda #1<<(L-2)").mode, Mode::Immediate);

        // The same reference, settled: the planned absolute form holds it
        // wherever it lands.
        let low: HashMap<String, i64> = [("L".to_string(), 0x12)].into_iter().collect();
        let res = SymResolver::new(&low, false, 0);
        let bytes = encode_instruction("lda", &plan("lda L"), "L", 0, &res).unwrap();
        assert_eq!(bytes, [0xAD, 0x12, 0x00]);

        // Unknown symbols and real arithmetic errors surface in pass 2.
        let e = asm(Cpu::M6502, "lda nope").unwrap_err();
        assert!(e.contains("undefined symbol"), "{e}");
        let zero: HashMap<String, i64> = [("L".to_string(), 0)].into_iter().collect();
        let res = SymResolver::new(&zero, false, 0);
        let e = encode_instruction("lda", &plan("lda #100/L"), "#100/L", 0, &res).unwrap_err();
        assert!(e.contains("division by zero"), "{e}");
    }

    #[test]
    fn branches() {
        let at = |text: &str, pc: u32| assemble_at(Cpu::M65C02, text, &HashMap::new(), pc);
        // Reach: 127 forward, 128 back, from the following instruction.
        assert_eq!(at("bne $0081", 0).unwrap(), [0xD0, 0x7F]);
        assert!(at("bne $0082", 0).is_err());
        assert_eq!(at("bne $1000", 0x107E).unwrap(), [0xD0, 0x80]);
        assert!(at("bne $1000", 0x107F).is_err());
        // An address at the other end of the address space is reachable.
        assert_eq!(at("bra $ffff", 0).unwrap(), [0x80, 0xFD]);
        assert_eq!(at("bra $0001", 0xFFFE).unwrap(), [0x80, 0x01]);
        assert_eq!(at("bne $ff82", 0).unwrap(), [0xD0, 0x80]);
        assert!(at("bne $ff7d", 0).is_err());
        // So is a target computed past either end.
        assert_eq!(at("bra *+3", 0xFFFE).unwrap(), [0x80, 0x01]);
        assert_eq!(at("bne *-3", 0).unwrap(), [0xD0, 0xFB]);
        // Anything else outside the address space is not a target.
        for text in ["bne $10005", "bne $7fffffff00000005", "bne 0-$10000"] {
            assert!(at(text, 0).is_err(), "{text}");
        }
    }

    #[test]
    fn errors() {
        // `slo` exists on the 6502X level only
        assert!(asm(Cpu::M6502, "slo $12").is_err());
        assert!(asm(Cpu::M65C02, "slo $12").is_err());
        assert_eq!(asm(Cpu::M6502X, "slo $12").unwrap(), [0x07, 0x12]);
        // There is no `STA #`; `BIT #` is a 65C02 addition.
        assert!(asm(Cpu::M6502, "sta #$12").is_err());
        assert!(asm(Cpu::M6502, "bit #$12").is_err());
        assert_eq!(asm(Cpu::M65C02, "bit #$12").unwrap(), [0x89, 0x12]);
        // Operand ranges.
        assert!(asm(Cpu::M6502, "lda #256").is_err());
        assert!(asm(Cpu::M6502, "lda #-1").is_err());
        assert!(asm(Cpu::M6502, "lda $10000").is_err());
        assert!(asm(Cpu::M6502, "lda ($100),y").is_err());
        assert!(asm(Cpu::M6502, "jmp -1").is_err());
        let e = asm(Cpu::M6502, "nope").unwrap_err();
        assert!(e.contains("unknown instruction"), "{e}");
        assert!(asm(Cpu::M6502, "brk 1").is_err());
        assert!(asm(Cpu::M6502, "lda").is_err());
    }

    /// A plan and operand text that do not belong together are an error,
    /// not a panic.
    #[test]
    fn mismatched_plan_is_an_error() {
        let table = HashMap::new();
        let res = SymResolver::new(&table, false, 0);
        let plan = plan_instruction(Cpu::M6502, "lda", "#1", &res).unwrap();
        assert!(encode_instruction("lda", &plan, "", 0, &res).is_err());
        assert!(encode_instruction("lda", &plan, "a", 0, &res).is_err());
        let plan = plan_instruction(Cpu::M65C02, "bbr0", "1, *", &res).unwrap();
        assert!(encode_instruction("bbr0", &plan, "1", 0, &res).is_err());
    }
}
