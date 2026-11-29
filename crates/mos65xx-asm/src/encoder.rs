//! Instruction encoding: map `(mnemonic, operands)` to an opcode and operand
//! bytes for a given CPU level.
//!
//! Two functions, one per assembler pass:
//!
//! * [`plan_instruction`] chooses the addressing mode and canonical opcode
//!   (pass 1, address layout).
//! * [`encode_instruction`] emits the bytes of a planned instruction
//!   (pass 2) and validates every operand value against the planned mode.
//!
//! # Operand disambiguation
//!
//! `#expr` is always immediate. A bare address is zero-page when its value
//! is known in pass 1 and below 256 and the mnemonic has a zero-page form;
//! otherwise it is absolute. A forward reference is therefore always
//! absolute: its value is not known when the layout is fixed, and the
//! absolute form holds any address. `($zz,x)` is indexed-indirect (or
//! `JMP (abs,x)`), `($zz),y` indirect-indexed, `($zz)` zero-page indirect
//! (or `JMP (abs)`). A branch mnemonic takes its target address.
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
use mos65xx_core::operands::Operand;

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
}

impl<'a> SymResolver<'a> {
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

/// The syntactic shape of one operand, with the inner expression text.
#[derive(Debug, Clone, Copy)]
enum Shape<'a> {
    /// `a` / `A` -> accumulator (or implied, when there is none).
    Accumulator,
    /// `#expr` -> [`Mode::Immediate`].
    Immediate(&'a str),
    /// `($zz,x)` -> [`Mode::IndexedIndirect`] (or [`Mode::IndirectX`]).
    ParenX(&'a str),
    /// `($zz),y` -> [`Mode::IndirectIndexed`].
    ParenY(&'a str),
    /// `($zz)` -> [`Mode::ZeropageIndirect`] (or [`Mode::Indirect`]).
    Paren(&'a str),
    /// `zz,x` -> [`Mode::ZeropageX`] / [`Mode::AbsoluteX`].
    SuffixX(&'a str),
    /// `zz,y` -> [`Mode::ZeropageY`] / [`Mode::AbsoluteY`].
    SuffixY(&'a str),
    /// Bare expression: a zero-page/absolute address, or a branch target.
    Bare(&'a str),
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

/// Pick the mode for one operand against the available modes. `value` is
/// `None` when the expression names a forward reference.
fn choose_mode(
    mnemonic: &str,
    shape: &Shape<'_>,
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
        Shape::Accumulator => {
            if has(Mode::Accumulator) {
                Ok(Mode::Accumulator)
            } else {
                pick(Mode::Implied)
            }
        }
        Shape::Immediate(_) => pick(Mode::Immediate),
        // `jmp ($zzzz,x)` takes a 16-bit vector; every other mnemonic an
        // 8-bit zero-page base.
        Shape::ParenX(_) => {
            if has(Mode::IndirectX) {
                Ok(Mode::IndirectX)
            } else {
                pick(Mode::IndexedIndirect)
            }
        }
        Shape::ParenY(_) => pick(Mode::IndirectIndexed),
        Shape::Paren(_) => {
            if has(Mode::ZeropageIndirect) {
                Ok(Mode::ZeropageIndirect)
            } else {
                pick(Mode::Indirect)
            }
        }
        Shape::SuffixX(_) => by_size(Mode::ZeropageX, Mode::AbsoluteX),
        Shape::SuffixY(_) => by_size(Mode::ZeropageY, Mode::AbsoluteY),
        // A branch mnemonic has no other form: the address is its target.
        Shape::Bare(_) if has(Mode::Relative) => Ok(Mode::Relative),
        Shape::Bare(_) => by_size(Mode::Zeropage, Mode::Absolute),
    }
}

/// Classify the syntax of one operand.
fn shape_of(op: &Operand) -> Shape<'_> {
    let t = op.text().trim();
    if op.is_immediate() {
        return Shape::Immediate(t);
    }
    if t.eq_ignore_ascii_case("a") {
        return Shape::Accumulator;
    }
    // Trailing `,x` / `,y` index letter.
    let bytes = t.as_bytes();
    if bytes.len() >= 3
        && bytes[bytes.len() - 2] == b','
        && matches!(bytes[bytes.len() - 1], b'x' | b'X' | b'y' | b'Y')
    {
        let base = t[..t.len() - 2].trim();
        if base.starts_with('(') && base.ends_with(')') {
            let inner = &base[1..base.len() - 1];
            return match bytes[bytes.len() - 1] {
                b'x' | b'X' => Shape::ParenX(inner),
                _ => Shape::ParenY(inner),
            };
        }
        return match bytes[bytes.len() - 1] {
            b'x' | b'X' => Shape::SuffixX(base),
            _ => Shape::SuffixY(base),
        };
    }
    if t.starts_with('(') && t.ends_with(')') {
        let inner = &t[1..t.len() - 1];
        // `($zz,x)` carries the index inside the parentheses.
        let ib = inner.as_bytes();
        if ib.len() >= 3 && ib[ib.len() - 2] == b',' && matches!(ib[ib.len() - 1], b'x' | b'X') {
            return Shape::ParenX(&inner[..inner.len() - 2]);
        }
        return Shape::Paren(inner);
    }
    Shape::Bare(t)
}

/// Evaluate one operand expression; `None` when it names a forward
/// reference (pass 1 only).
fn eval_op(text: &str, res: &mut SymResolver<'_>) -> Result<Option<i64>, EncodeError> {
    res.assumed.set(false);
    let v = eval_expr(text, Some(res.pc as u64), &|name| res.call(name))
        .map_err(|e| format!("bad expression `{text}`: {e}"))?;
    Ok(if res.assumed.get() { None } else { Some(v) })
}

/// Rejoin a comma-separated index register: `$12,y` tokenizes into two
/// operands, the second being a bare `x`/`y` token.
fn merge_suffix(ops: &[Operand]) -> Vec<Operand> {
    if ops.len() == 2 {
        let t = ops[1].text().trim().to_ascii_lowercase();
        if (t == "x" || t == "y") && !ops[0].is_immediate() && !ops[1].is_immediate() {
            let merged = format!("{},{}", ops[0].text().trim(), t);
            return vec![Operand::Expr(merged)];
        }
    }
    ops.to_vec()
}

/// Pass 1: choose the mode and canonical opcode for an instruction.
///
/// A branch takes one target operand; `BBRn`/`BBSn` take
/// `(zero-page, target)`.
pub fn plan_instruction(
    cpu: Cpu,
    mnemonic: &str,
    ops: &[Operand],
    res: &mut SymResolver<'_>,
) -> Result<Plan, EncodeError> {
    let ops: Vec<Operand> = merge_suffix(ops);
    let modes = modes_for(cpu, mnemonic);
    if modes.is_empty() {
        return Err(format!(
            "unknown instruction `{mnemonic}` on the {cpu} (see `--cpu` / `.setcpu`)"
        ));
    }
    let mode = match ops.len() {
        0 => {
            if modes.contains_key(&Mode::Accumulator) {
                Mode::Accumulator
            } else if modes.contains_key(&Mode::Implied) {
                Mode::Implied
            } else {
                return Err(no_such_mode(mnemonic, Mode::Implied, &modes));
            }
        }
        1 => {
            let shape = shape_of(&ops[0]);
            let value = match &shape {
                Shape::Immediate(t) | Shape::Bare(t) => eval_op(t, res)?,
                Shape::ParenX(t) | Shape::ParenY(t) | Shape::Paren(t) => eval_op(t, res)?,
                Shape::SuffixX(t) | Shape::SuffixY(t) => eval_op(t, res)?,
                Shape::Accumulator => None,
            };
            choose_mode(mnemonic, &shape, value, &modes)?
        }
        2 => {
            if !modes.contains_key(&Mode::BitBranch) {
                return Err(format!("{mnemonic}: takes at most one operand"));
            }
            // Validate the zero-page expression's syntax now; the value is
            // encoded in pass 2.
            let _ = eval_op(ops[0].text(), res)?;
            Mode::BitBranch
        }
        n => return Err(format!("{mnemonic}: too many operands ({n}, at most 2)")),
    };
    let opcode = modes[&mode];
    Ok(Plan {
        mode,
        opcode,
        len: mode.len(),
    })
}

/// The base expression of an operand: everything before the `,x`/`,y`
/// index letter, inside the parentheses.
fn base_text(op: &Operand) -> &str {
    let t = op.text().trim();
    let bytes = t.as_bytes();
    let index_suffixed = bytes.len() >= 3
        && bytes[bytes.len() - 2] == b','
        && matches!(bytes[bytes.len() - 1], b'x' | b'X' | b'y' | b'Y');
    let body = if index_suffixed {
        t[..t.len() - 2].trim()
    } else {
        t
    };
    if body.starts_with('(') && body.ends_with(')') {
        let inner = &body[1..body.len() - 1];
        // `($zz,x)` keeps the index inside the parens; strip it.
        let ib = inner.as_bytes();
        if ib.len() >= 3
            && ib[ib.len() - 2] == b','
            && matches!(ib[ib.len() - 1], b'x' | b'X' | b'y' | b'Y')
        {
            return inner[..inner.len() - 2].trim();
        }
        inner
    } else {
        body
    }
}

fn eval_required(text: &str, res: &mut SymResolver<'_>) -> Result<i64, EncodeError> {
    match eval_op(text, res)? {
        Some(v) => Ok(v),
        // Pass 1 is the only caller that may see forward references, and
        // it never reaches the byte emitters.
        None => unreachable!("forward reference reached the encoder"),
    }
}

/// Append an 8-bit operand; `what` names it in the range error.
fn push_u8(
    mnemonic: &str,
    what: &str,
    text: &str,
    res: &mut SymResolver<'_>,
    out: &mut Vec<u8>,
) -> Result<(), EncodeError> {
    let v = eval_required(text, res)?;
    let byte = u8::try_from(v)
        .map_err(|_| format!("{mnemonic}: {what} operand out of range: {v} (0..=255)"))?;
    out.push(byte);
    Ok(())
}

fn push_u16(
    mnemonic: &str,
    text: &str,
    res: &mut SymResolver<'_>,
    out: &mut Vec<u8>,
) -> Result<(), EncodeError> {
    let v = eval_required(text, res)?;
    let word = u16::try_from(v)
        .map_err(|_| format!("{mnemonic}: address out of range: {v} (0..=65535)"))?;
    out.extend_from_slice(&word.to_le_bytes());
    Ok(())
}

/// Displacement from the end of the instruction at `pc` to the target.
///
/// The program counter is 16 bits wide and wraps, so a branch at `$0000`
/// reaches `$FFFF` with displacement -3. The distance is therefore taken
/// modulo 64K before it is range-checked.
fn branch_offset(
    mnemonic: &str,
    text: &str,
    pc: u32,
    len: u8,
    res: &mut SymResolver<'_>,
) -> Result<u8, EncodeError> {
    let target = eval_required(text, res)?;
    let next = i64::from(pc) + i64::from(len);
    let offset = (target.wrapping_sub(next) as u16) as i16;
    i8::try_from(offset).map(|o| o as u8).map_err(|_| {
        format!("{mnemonic}: branch out of range (offset {offset}, allowed -128..=127)")
    })
}

/// Pass 2: emit the bytes of a planned instruction, revalidating operand
/// values against the planned mode.
pub fn encode_instruction(
    mnemonic: &str,
    plan: &Plan,
    ops: &[Operand],
    pc: u32,
    res: &mut SymResolver<'_>,
) -> Result<Vec<u8>, EncodeError> {
    let ops: Vec<Operand> = merge_suffix(ops);
    let mut out = vec![plan.opcode];
    match plan.mode {
        Mode::Implied | Mode::Accumulator => {}
        Mode::Immediate => {
            let Shape::Immediate(t) = shape_of(&ops[0]) else {
                unreachable!("plan/encode mode mismatch");
            };
            push_u8(mnemonic, "immediate", t, res, &mut out)?;
        }
        Mode::Zeropage | Mode::ZeropageX | Mode::ZeropageY => {
            push_u8(mnemonic, "zero-page", base_text(&ops[0]), res, &mut out)?;
        }
        Mode::Absolute | Mode::AbsoluteX | Mode::AbsoluteY => {
            push_u16(mnemonic, base_text(&ops[0]), res, &mut out)?;
        }
        Mode::IndexedIndirect => {
            let Shape::ParenX(base) = shape_of(&ops[0]) else {
                unreachable!("plan/encode mode mismatch");
            };
            push_u8(mnemonic, "zero-page", base, res, &mut out)?;
        }
        Mode::IndirectIndexed => {
            let Shape::ParenY(base) = shape_of(&ops[0]) else {
                unreachable!("plan/encode mode mismatch");
            };
            push_u8(mnemonic, "zero-page", base, res, &mut out)?;
        }
        Mode::ZeropageIndirect => {
            let Shape::Paren(base) = shape_of(&ops[0]) else {
                unreachable!("plan/encode mode mismatch");
            };
            push_u8(mnemonic, "zero-page", base, res, &mut out)?;
        }
        Mode::Indirect | Mode::IndirectX => {
            let base = match shape_of(&ops[0]) {
                Shape::Paren(base) | Shape::ParenX(base) => base,
                _ => unreachable!("plan/encode mode mismatch"),
            };
            push_u16(mnemonic, base, res, &mut out)?;
        }
        Mode::Relative => {
            out.push(branch_offset(
                mnemonic,
                base_text(&ops[0]),
                pc,
                plan.len,
                res,
            )?);
        }
        Mode::BitBranch => {
            push_u8(mnemonic, "zero-page", base_text(&ops[0]), res, &mut out)?;
            out.push(branch_offset(
                mnemonic,
                base_text(&ops[1]),
                pc,
                plan.len,
                res,
            )?);
        }
    }
    debug_assert_eq!(out.len() as u8, plan.len);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mos65xx_core::operands::parse_operand;

    fn assemble_one(
        cpu: Cpu,
        text: &str,
        table: &HashMap<String, i64>,
        pc: u32,
    ) -> Result<Vec<u8>, String> {
        let (mn, op) = text.split_once(' ').unwrap_or((text, ""));
        let ops: Vec<Operand> = mos65xx_core::tokens::split_operands(op)
            .iter()
            .map(|s| parse_operand(s))
            .collect();
        let mut res = SymResolver::new(table, false, pc);
        let plan = plan_instruction(cpu, mn, &ops, &mut res)?;
        encode_instruction(mn, &plan, &ops, pc, &mut res)
    }

    #[test]
    fn basic_forms() {
        let t: HashMap<String, i64> = HashMap::new();
        assert_eq!(assemble_one(Cpu::M6502, "brk", &t, 0).unwrap(), vec![0x00]);
        assert_eq!(
            assemble_one(Cpu::M6502, "lda #$12", &t, 0).unwrap(),
            vec![0xA9, 0x12]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "lda $12", &t, 0).unwrap(),
            vec![0xA5, 0x12]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "lda $3456", &t, 0).unwrap(),
            vec![0xAD, 0x56, 0x34]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "ora ($12,x)", &t, 0).unwrap(),
            vec![0x01, 0x12]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "lda ($12),y", &t, 0).unwrap(),
            vec![0xB1, 0x12]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "ldx $12,y", &t, 0).unwrap(),
            vec![0xB6, 0x12]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "sta $12,x", &t, 0).unwrap(),
            vec![0x95, 0x12]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "sta $3456,y", &t, 0).unwrap(),
            vec![0x99, 0x56, 0x34]
        );
        assert_eq!(
            assemble_one(Cpu::M6502, "asl a", &t, 0).unwrap(),
            vec![0x0A]
        );
        assert_eq!(
            assemble_one(Cpu::M65C02, "tsb $12", &t, 0).unwrap(),
            vec![0x04, 0x12]
        );
        // 2-byte branch at *+122 encodes 0x78 (offset 120)
        assert_eq!(
            assemble_one(Cpu::M65C02, "bra *+122", &t, 0).unwrap(),
            vec![0x80, 0x78]
        );
    }

    #[test]
    fn bit_branch() {
        let t: HashMap<String, i64> = HashMap::new();
        // 3-byte BBR: offset = 122 - 3 = 119 = 0x77
        assert_eq!(
            assemble_one(Cpu::M65C02, "bbr0 $12,*+122", &t, 0).unwrap(),
            vec![0x0F, 0x12, 0x77]
        );
    }

    #[test]
    fn size_selection() {
        let t: HashMap<String, i64> = [("zp".to_string(), 0x12), ("far".to_string(), 0x1234)]
            .into_iter()
            .collect();
        let asm = |text: &str| assemble_one(Cpu::M6502, text, &t, 0).unwrap();
        assert_eq!(asm("lda zp"), vec![0xA5, 0x12]);
        assert_eq!(asm("lda far"), vec![0xAD, 0x34, 0x12]);
        assert_eq!(asm("lda zp,x"), vec![0xB5, 0x12]);
        assert_eq!(asm("lda far,x"), vec![0xBD, 0x34, 0x12]);
        // No zero-page,Y form of LDA/STA: a small address is still valid.
        assert_eq!(asm("lda zp,y"), vec![0xB9, 0x12, 0x00]);
        assert_eq!(asm("sta $12,y"), vec![0x99, 0x12, 0x00]);
        assert_eq!(asm("ldx zp,y"), vec![0xB6, 0x12]);
        // No zero-page form of JMP/JSR.
        assert_eq!(asm("jmp zp"), vec![0x4C, 0x12, 0x00]);
        assert_eq!(asm("jmp (zp)"), vec![0x6C, 0x12, 0x00]);
        assert_eq!(asm("sei"), vec![0x78]);
    }

    #[test]
    fn forward_references_are_absolute() {
        let empty: HashMap<String, i64> = HashMap::new();
        let plan = |text: &str| {
            let (mn, op) = text.split_once(' ').unwrap();
            let mut res = SymResolver::new(&empty, true, 0);
            plan_instruction(Cpu::M65C02, mn, &[parse_operand(op)], &mut res).unwrap()
        };
        assert_eq!(plan("lda L").mode, Mode::Absolute);
        assert_eq!(plan("lda L,x").mode, Mode::AbsoluteX);
        assert_eq!(plan("ldx L,y").mode, Mode::AbsoluteY);
        assert_eq!(plan("bne L").mode, Mode::Relative);
        // Zero-page is the only form these have; pass 2 checks the value.
        assert_eq!(plan("rmb0 L").mode, Mode::Zeropage);
        assert_eq!(plan("lda (L),y").mode, Mode::IndirectIndexed);

        // The same reference, settled: the planned absolute form holds it
        // wherever it lands.
        let low: HashMap<String, i64> = [("L".to_string(), 0x12)].into_iter().collect();
        let ops = [parse_operand("L")];
        let mut res = SymResolver::new(&low, false, 0);
        let bytes = encode_instruction("lda", &plan("lda L"), &ops, 0, &mut res).unwrap();
        assert_eq!(bytes, vec![0xAD, 0x12, 0x00]);

        // Unknown symbols are an error in pass 2.
        let e = assemble_one(Cpu::M6502, "lda nope", &empty, 0).unwrap_err();
        assert!(e.contains("undefined symbol"), "{e}");
    }

    #[test]
    fn branches_wrap_at_64k() {
        let t: HashMap<String, i64> = HashMap::new();
        let asm = |text: &str, pc: u32| assemble_one(Cpu::M65C02, text, &t, pc);
        assert_eq!(asm("bra $ffff", 0).unwrap(), vec![0x80, 0xFD]);
        assert_eq!(asm("bra $0001", 0xFFFE).unwrap(), vec![0x80, 0x01]);
        assert_eq!(asm("bra *+3", 0xFFFE).unwrap(), vec![0x80, 0x01]);
        assert_eq!(asm("bne $0081", 0).unwrap(), vec![0xD0, 0x7F]);
        assert!(asm("bne $0082", 0).is_err());
        assert!(asm("bne $ff7d", 0).is_err());
        assert_eq!(asm("bne $ff82", 0).unwrap(), vec![0xD0, 0x80]);
    }

    #[test]
    fn errors() {
        let t: HashMap<String, i64> = HashMap::new();
        // `slo` exists on the 6502X level only
        assert!(assemble_one(Cpu::M6502, "slo $12", &t, 0).is_err());
        assert!(assemble_one(Cpu::M65C02, "slo $12", &t, 0).is_err());
        assert_eq!(
            assemble_one(Cpu::M6502X, "slo $12", &t, 0).unwrap(),
            vec![0x07, 0x12]
        );
        // There is no `STA #`; `BIT #` is a 65C02 addition.
        assert!(assemble_one(Cpu::M6502, "sta #$12", &t, 0).is_err());
        assert!(assemble_one(Cpu::M6502, "bit #$12", &t, 0).is_err());
        assert_eq!(
            assemble_one(Cpu::M65C02, "bit #$12", &t, 0).unwrap(),
            vec![0x89, 0x12]
        );
        // An index register does not attach to an immediate.
        assert!(assemble_one(Cpu::M6502, "lda #1,x", &t, 0).is_err());
        // Operand ranges.
        assert!(assemble_one(Cpu::M6502, "lda #256", &t, 0).is_err());
        assert!(assemble_one(Cpu::M6502, "lda #-1", &t, 0).is_err());
        assert!(assemble_one(Cpu::M6502, "lda $10000", &t, 0).is_err());
        assert!(assemble_one(Cpu::M6502, "lda ($100),y", &t, 0).is_err());
        // branch range
        let e = assemble_one(Cpu::M6502, "bpl *+200", &t, 0).unwrap_err();
        assert!(e.contains("out of range"), "{e}");
        // unknown mnemonic
        let e = assemble_one(Cpu::M6502, "nope", &t, 0).unwrap_err();
        assert!(e.contains("unknown instruction"), "{e}");
        // too many operands
        assert!(assemble_one(Cpu::M6502, "lda $1,$2", &t, 0).is_err());
    }
}
