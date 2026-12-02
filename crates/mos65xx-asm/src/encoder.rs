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
//! | `expr` | zero-page, absolute or long address; the target of a branch |
//! | `expr,x` / `expr,y` | indexed |
//! | `(expr,x)` | indexed-indirect, or `JMP (abs,x)` |
//! | `(expr),y` | indirect-indexed |
//! | `(expr)` | zero-page indirect, or `JMP (abs)` |
//! | `[expr]` / `[expr],y` | indirect long (65816), or `JML [abs]` |
//! | `expr,s` / `(expr,s),y` | stack-relative (65816) |
//! | `expr, expr` | `BBRn`/`BBSn`: zero-page address and branch target; `MVN`/`MVP`: source and destination, each `#bank` or a 24-bit address |
//!
//! Blanks around commas, parentheses and brackets do not matter. An operand
//! counts as parenthesized only when its first parenthesis closes at its
//! last character, so `(2)+(3)` is an expression.
//!
//! # The size of an address
//!
//! An address operand comes in up to three sizes: zero page (one byte),
//! absolute (two) and, on the 65816, long (three). `z:`, `a:` or `f:` in
//! front of the expression forces one. Otherwise
//! [`mos65xx_core::opcodes::auto_size`] picks it from the value, if the
//! value is known in pass 1. A forward reference takes the absolute form:
//! its value is not known when the layout is fixed.
//!
//! On the 65816 a value above `$FFFF` carries a bank byte. In the bank of
//! the instruction it is the address within that bank and fits an absolute
//! operand; that is exact for jumps and calls, which stay in the program
//! bank, and assumes for data that the data bank is the program bank.
//!
//! # Immediate operands
//!
//! An immediate operand of the 65816 is as wide as the register it is for.
//! The widths in effect are an input of the plan; the assembler takes them
//! from the `.a8`/`.a16`/`.i8`/`.i16` directives.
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
use mos65xx_core::opcodes::{Mode, Size, TABLE, Widths, auto_size};
use mos65xx_core::tokens::split_args;

use crate::expr::{Lookup, eval_expr};
use crate::output::address;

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
    /// `(expr,s),y`.
    ParenSY(&'a str),
    /// `[expr]`.
    Bracket(&'a str),
    /// `[expr],y`.
    BracketY(&'a str),
    /// `expr,x`.
    IndexX(&'a str),
    /// `expr,y`.
    IndexY(&'a str),
    /// `expr,s`.
    IndexS(&'a str),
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
            | Shape::ParenSY(e)
            | Shape::Bracket(e)
            | Shape::BracketY(e)
            | Shape::IndexX(e)
            | Shape::IndexY(e)
            | Shape::IndexS(e)
            | Shape::Bare(e) => Some(e),
        }
    }
}

/// An operand: its shape and the size a `z:`, `a:` or `f:` prefix forces
/// on its address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Operand<'a> {
    shape: Shape<'a>,
    forced: Option<Size>,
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

const ALL_MODES: [Mode; 27] = [
    Mode::Implied,
    Mode::Accumulator,
    Mode::Immediate,
    Mode::ImmediateM,
    Mode::ImmediateX,
    Mode::Zeropage,
    Mode::ZeropageX,
    Mode::ZeropageY,
    Mode::Absolute,
    Mode::AbsoluteX,
    Mode::AbsoluteY,
    Mode::AbsoluteLong,
    Mode::AbsoluteLongX,
    Mode::IndexedIndirect,
    Mode::IndirectIndexed,
    Mode::ZeropageIndirect,
    Mode::IndirectLong,
    Mode::IndirectLongY,
    Mode::Indirect,
    Mode::IndirectX,
    Mode::AbsoluteIndirectLong,
    Mode::StackRelative,
    Mode::StackRelativeIndirectY,
    Mode::Relative,
    Mode::RelativeLong,
    Mode::BitBranch,
    Mode::BlockMove,
];

fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Implied => "implied",
        Mode::Accumulator => "accumulator",
        Mode::Immediate | Mode::ImmediateM | Mode::ImmediateX => "immediate",
        Mode::Zeropage => "zero-page",
        Mode::ZeropageX => "zero-page,X",
        Mode::ZeropageY => "zero-page,Y",
        Mode::Absolute => "absolute",
        Mode::AbsoluteX => "absolute,X",
        Mode::AbsoluteY => "absolute,Y",
        Mode::AbsoluteLong => "long",
        Mode::AbsoluteLongX => "long,X",
        Mode::IndexedIndirect => "indexed-indirect",
        Mode::IndirectIndexed => "indirect-indexed",
        Mode::ZeropageIndirect => "zero-page indirect",
        Mode::IndirectLong => "indirect long",
        Mode::IndirectLongY => "indirect long,Y",
        Mode::Indirect => "absolute indirect",
        Mode::IndirectX => "absolute indirect,X",
        Mode::AbsoluteIndirectLong => "absolute indirect long",
        Mode::StackRelative => "stack-relative",
        Mode::StackRelativeIndirectY => "stack-relative indirect,Y",
        Mode::Relative => "relative",
        Mode::RelativeLong => "relative long",
        Mode::BitBranch => "bit-branch",
        Mode::BlockMove => "block-move",
    }
}

/// All modes `mnemonic` is available in on `cpu`, each with its canonical
/// opcode (see [`mos65xx_core::opcodes::canonical_opcode`]): the slot that
/// carries the same entry on the 6502, else the lowest.
pub fn modes_for(cpu: Cpu, mnemonic: &str) -> HashMap<Mode, u8> {
    let base = &TABLE[Cpu::M6502 as usize];
    let mut modes: HashMap<Mode, u8> = HashMap::new();
    for (op, entry) in TABLE[cpu as usize].iter().enumerate() {
        let Some(ins) = entry.filter(|ins| ins.mnemonic == mnemonic) else {
            continue;
        };
        let documented = |op: usize| base[op] == Some(ins);
        let slot = modes.entry(ins.mode).or_insert(op as u8);
        if documented(op) && !documented(usize::from(*slot)) {
            *slot = op as u8;
        }
    }
    modes
}

fn no_such_mode(mnemonic: &str, wanted: &str, modes: &HashMap<Mode, u8>) -> EncodeError {
    let mut have: Vec<&'static str> = ALL_MODES
        .iter()
        .filter(|m| modes.contains_key(*m))
        .map(|m| mode_name(*m))
        .collect();
    have.dedup();
    format!(
        "{mnemonic}: no {wanted} form; available: {}",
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

/// The inside of `text` if it is wrapped in one pair of square brackets.
/// An expression has no brackets of its own.
fn bracketed(text: &str) -> Option<&str> {
    let inner = text.strip_prefix('[')?.strip_suffix(']')?.trim();
    (!inner.is_empty() && !inner.contains(['[', ']'])).then_some(inner)
}

/// The register a field names in index position, if it is one.
fn index_of(field: &str) -> Option<char> {
    match field {
        "x" | "X" => Some('x'),
        "y" | "Y" => Some('y'),
        "s" | "S" => Some('s'),
        _ => None,
    }
}

/// The expression inside a pair of parentheses and the `,x` or `,s` that
/// follows it there.
fn inside(inner: &str) -> Option<(&str, Option<char>)> {
    match split_args(inner).as_slice() {
        [expr] if !expr.is_empty() => Some((expr, None)),
        [expr, index] if !expr.is_empty() => match index_of(index) {
            Some(register @ ('x' | 's')) => Some((expr, Some(register))),
            _ => None,
        },
        _ => None,
    }
}

/// Split a size prefix (`z:`, `a:`, `f:`) off an address expression.
fn size_prefix(expr: &str) -> (Option<Size>, &str) {
    let size = match expr.as_bytes() {
        [letter, b':', _, ..] => match letter.to_ascii_lowercase() {
            b'z' => Some(Size::Direct),
            b'a' => Some(Size::Absolute),
            b'f' => Some(Size::Long),
            _ => None,
        },
        _ => None,
    };
    match size {
        Some(_) => (size, expr[2..].trim_start()),
        None => (None, expr),
    }
}

/// An address operand of the given shape, with its size prefix split off.
fn sized<'a>(shape: fn(&'a str) -> Shape<'a>, expr: &'a str) -> Operand<'a> {
    let (forced, expr) = size_prefix(expr);
    Operand {
        shape: shape(expr),
        forced,
    }
}

/// Classify the operand text of an instruction that takes one operand.
fn shape_of(text: &str) -> Result<Operand<'_>, EncodeError> {
    let plain = |shape| Operand {
        shape,
        forced: None,
    };
    let text = text.trim();
    if text.is_empty() {
        return Ok(plain(Shape::None));
    }
    if text.eq_ignore_ascii_case("a") {
        return Ok(plain(Shape::Accumulator));
    }
    let fields = split_args(text);
    if fields.iter().any(|f| f.is_empty()) {
        return Err("empty operand".into());
    }
    if let Some(expr) = text.strip_prefix('#') {
        let expr = expr.trim();
        return if fields.len() == 1 && !expr.is_empty() {
            Ok(plain(Shape::Immediate(expr)))
        } else {
            Err(format!("`{text}` is not an immediate operand"))
        };
    }
    let operand = match fields.as_slice() {
        [one] => match (bracketed(one), enclosed(one)) {
            (Some(inner), _) => Some(plain(Shape::Bracket(inner))),
            (None, Some(inner)) => match inside(inner) {
                Some((expr, Some('x'))) => Some(plain(Shape::ParenX(expr))),
                Some((expr, None)) => Some(plain(Shape::Paren(expr))),
                // `(expr,s)` exists with `,y` behind it only.
                _ => None,
            },
            (None, None) => Some(sized(Shape::Bare, one)),
        },
        [base, index] => match (bracketed(base), enclosed(base), index_of(index)) {
            (Some(inner), _, Some('y')) => Some(plain(Shape::BracketY(inner))),
            (Some(_), _, _) => None,
            (None, None, Some('x')) => Some(sized(Shape::IndexX, base)),
            (None, None, Some('y')) => Some(sized(Shape::IndexY, base)),
            (None, None, Some(_)) => Some(plain(Shape::IndexS(base))),
            // `(expr),y` and `(expr,s),y` exist; `(expr),x` and
            // `(expr,x),y` do not.
            (None, Some(inner), Some('y')) => match inside(inner) {
                Some((expr, None)) => Some(plain(Shape::ParenY(expr))),
                Some((expr, Some('s'))) => Some(plain(Shape::ParenSY(expr))),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    operand.ok_or_else(|| format!("`{text}` is not an operand form"))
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

/// The two operands of a block move, source first: each a bank byte
/// written as an immediate (`#$7e`), or an address whose bank is meant
/// (`$7e2000`).
fn block_move_operands<'a>(
    mnemonic: &str,
    text: &'a str,
) -> Result<(&'a str, &'a str), EncodeError> {
    match split_args(text).as_slice() {
        [source, destination] if !source.is_empty() && !destination.is_empty() => {
            Ok((source, destination))
        }
        _ => Err(format!("{mnemonic}: takes a source and a destination bank")),
    }
}

/// The bank byte a block-move operand names. `#expr` is the bank itself.
/// Any other value is an address, and its bank is meant; an address
/// without a bank byte is refused, because `mvn $7e,$7f` reads as two
/// bank-zero addresses where a bank number may have been meant.
fn block_move_bank(
    mnemonic: &str,
    what: &str,
    field: &str,
    res: &SymResolver<'_>,
) -> Result<u8, EncodeError> {
    match field.strip_prefix('#') {
        Some(expr) => operand_u8(mnemonic, what, expr.trim(), res),
        None => {
            let v = eval_settled(field, res)?;
            match v {
                0x1_0000..=0xFF_FFFF => Ok((v >> 16) as u8),
                0..=0xFFFF => Err(format!(
                    "{mnemonic}: `{field}` is an address in bank zero; write `#{field}` for bank {v}, or `#0`"
                )),
                _ => Err(format!("{mnemonic}: {what} address out of range: {v}")),
            }
        }
    }
}

/// The modes `mnemonic` is assembled in on `cpu`. `JMP` takes the long
/// forms of `JML` as well.
fn assembled_modes(cpu: Cpu, mnemonic: &str) -> HashMap<Mode, u8> {
    let mut modes = modes_for(cpu, mnemonic);
    if mnemonic == "jmp" {
        for (mode, opcode) in modes_for(cpu, "jml") {
            modes.entry(mode).or_insert(opcode);
        }
    }
    modes
}

/// Pick the mode for one operand against the available modes. `value` is
/// `None` when the expression names a forward reference; `pc` is the
/// address of the instruction.
fn choose_mode(
    mnemonic: &str,
    operand: Operand<'_>,
    value: Option<i64>,
    pc: u32,
    modes: &HashMap<Mode, u8>,
) -> Result<Mode, EncodeError> {
    let has = |m: Mode| modes.contains_key(&m);
    let pick = |m: Mode| -> Result<Mode, EncodeError> {
        if has(m) {
            Ok(m)
        } else {
            Err(no_such_mode(mnemonic, mode_name(m), modes))
        }
    };
    // An address in one of up to three sizes. A forced size is taken as it
    // is. A known value picks its size; a forward reference is laid out
    // like an address that needs the absolute form. Pass 2 rejects a
    // value that does not fit the form chosen here.
    let by_size = |family: [Option<Mode>; 3]| -> Result<Mode, EncodeError> {
        let size = match operand.forced {
            Some(size) => size,
            None => auto_size(
                value.unwrap_or(0x100),
                pc,
                family.map(|m| m.is_some_and(has)),
            ),
        };
        match family[size as usize] {
            Some(mode) => pick(mode),
            None => Err(no_such_mode(mnemonic, "long,Y", modes)),
        }
    };
    let sizes = |m: Mode| m.sizes().map_or([None; 3], |(family, _)| family);
    match operand.shape {
        // `asl` alone means `asl a`.
        Shape::None if has(Mode::Accumulator) => Ok(Mode::Accumulator),
        Shape::None => pick(Mode::Implied),
        Shape::Accumulator => pick(Mode::Accumulator),
        // `cop $12`, `wdm $12` and `brk $12` take a bare value as their
        // signature byte. Any other immediate needs its `#`, so that
        // `rep $30` for `rep #$30` is caught.
        Shape::Bare(_) if matches!(mnemonic, "cop" | "wdm" | "brk") && has(Mode::Immediate) => {
            Ok(Mode::Immediate)
        }
        // The 65816 has the immediate form in the width of a register.
        Shape::Immediate(_) if has(Mode::ImmediateM) => Ok(Mode::ImmediateM),
        Shape::Immediate(_) if has(Mode::ImmediateX) => Ok(Mode::ImmediateX),
        Shape::Immediate(_) => pick(Mode::Immediate),
        // `jmp ($zzzz,x)` takes a 16-bit vector; every other mnemonic an
        // 8-bit zero-page base.
        Shape::ParenX(_) if has(Mode::IndirectX) => Ok(Mode::IndirectX),
        Shape::ParenX(_) => pick(Mode::IndexedIndirect),
        Shape::ParenY(_) => pick(Mode::IndirectIndexed),
        Shape::Paren(_) if has(Mode::ZeropageIndirect) => Ok(Mode::ZeropageIndirect),
        // `jml ($zzzz)` is another spelling of `jml [$zzzz]`.
        Shape::Paren(_) if !has(Mode::Indirect) && has(Mode::AbsoluteIndirectLong) => {
            Ok(Mode::AbsoluteIndirectLong)
        }
        Shape::Paren(_) => pick(Mode::Indirect),
        Shape::ParenSY(_) => pick(Mode::StackRelativeIndirectY),
        // `jml [$zzzz]` takes a 16-bit vector address like `jmp ($zzzz)`.
        Shape::Bracket(_) if has(Mode::AbsoluteIndirectLong) => Ok(Mode::AbsoluteIndirectLong),
        Shape::Bracket(_) => pick(Mode::IndirectLong),
        Shape::BracketY(_) => pick(Mode::IndirectLongY),
        Shape::IndexX(_) => by_size(sizes(Mode::AbsoluteX)),
        Shape::IndexY(_) => by_size(sizes(Mode::AbsoluteY)),
        Shape::IndexS(_) => pick(Mode::StackRelative),
        // A branch mnemonic has no other form: the address is its target,
        // and its size is not for the source to choose.
        Shape::Bare(_) if has(Mode::Relative) || has(Mode::RelativeLong) => match operand.forced {
            Some(size) => Err(format!(
                "{mnemonic}: a branch target takes no `{}` prefix",
                size.prefix()
            )),
            None if has(Mode::Relative) => Ok(Mode::Relative),
            None => Ok(Mode::RelativeLong),
        },
        Shape::Bare(_) => by_size(sizes(Mode::Absolute)),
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
/// `operands` is everything after the mnemonic, comment excluded; `widths`
/// are the register widths in effect, which settle the length of an
/// immediate operand on the 65816.
pub fn plan_instruction(
    cpu: Cpu,
    widths: Widths,
    mnemonic: &str,
    operands: &str,
    res: &SymResolver<'_>,
) -> Result<Plan, EncodeError> {
    let modes = assembled_modes(cpu, mnemonic);
    if mnemonic == "brk" && !operands.trim().is_empty() {
        // `brk $12`: the byte after `BRK` is skipped by the CPU and read
        // by the handler as a signature, so it may be given here.
        let operand = shape_of(operands).map_err(|e| format!("{mnemonic}: {e}"))?;
        return match operand.shape {
            Shape::Bare(e) | Shape::Immediate(e) if operand.forced.is_none() => {
                eval_op(e, res)?;
                Ok(Plan {
                    mode: Mode::Immediate,
                    opcode: 0x00,
                    len: 2,
                })
            }
            _ => Err(format!("{mnemonic}: takes no operand or a signature byte")),
        };
    }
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
    } else if modes.contains_key(&Mode::BlockMove) {
        let (source, destination) = block_move_operands(mnemonic, operands)?;
        for field in [source, destination] {
            eval_op(field.strip_prefix('#').unwrap_or(field).trim(), res)?;
        }
        Mode::BlockMove
    } else {
        let operand = shape_of(operands).map_err(|e| format!("{mnemonic}: {e}"))?;
        let value = match operand.shape.expr() {
            Some(expr) => eval_op(expr, res)?,
            None => None,
        };
        choose_mode(mnemonic, operand, value, res.pc, &modes)?
    };
    Ok(Plan {
        mode,
        opcode: modes[&mode],
        len: mode.len_at(widths),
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

/// The 16-bit value of an address operand at `pc`.
///
/// A value up to `$FFFF` is the address. A larger one carries a bank
/// byte, which only the 65816 has: in the bank of `pc` it stands for the
/// address within that bank, and so does any bank where `a:` forced the
/// absolute form. `in_bank_zero` marks the operands the CPU reads from
/// bank zero whatever the program bank is (the vector of `JMP (abs)` and
/// `JML [abs]`); no bank byte is dropped from those. `hint` says what the
/// source can write instead when the bank does not fit.
fn operand_u16(
    mnemonic: &str,
    text: &str,
    cpu: Cpu,
    forced: bool,
    in_bank_zero: bool,
    hint: &str,
    res: &SymResolver<'_>,
) -> Result<u16, EncodeError> {
    let v = eval_settled(text, res)?;
    if let Ok(word) = u16::try_from(v) {
        return Ok(word);
    }
    let banked = cpu == Cpu::M65816 && (0x1_0000..=0xFF_FFFF).contains(&v);
    if banked && !in_bank_zero && (forced || v >> 16 == i64::from(res.pc >> 16)) {
        return Ok(v as u16);
    }
    Err(match (banked, in_bank_zero) {
        (true, true) => format!(
            "{mnemonic}: the vector is read from bank zero, and {} is not there",
            address(v as u32)
        ),
        (true, false) => format!(
            "{mnemonic}: address {} is in another bank than the instruction{hint}",
            address(v as u32)
        ),
        _ => format!("{mnemonic}: address out of range: {v} (0..=65535)"),
    })
}

/// Displacement from the end of the instruction at `pc` to the target, in
/// one byte or, for a long branch, in two.
///
/// The program counter is 16 bits wide and wraps within its bank, so a
/// branch at `$0000` reaches `$FFFF` with displacement -3. A target given
/// as an address of that bank, with or without the bank byte, may
/// therefore lie one bank size away. An address in another bank cannot be
/// reached at all, however near its number is. A value that is no address
/// of the CPU comes from arithmetic past an end of the address space
/// (`*-3` at `$0000`) and has to be within reach as written.
fn branch_offset(
    mnemonic: &str,
    text: &str,
    cpu: Cpu,
    pc: u32,
    len: u8,
    long: bool,
    res: &SymResolver<'_>,
) -> Result<i16, EncodeError> {
    let target = eval_settled(text, res)?;
    let next = i64::from(pc) + i64::from(len);
    let bank = i64::from(pc) & !0xFFFF;
    let fits = |d: &i64| match long {
        true => i16::try_from(*d).is_ok(),
        false => i8::try_from(*d).is_ok(),
    };
    let in_bank = (0..=0xFFFF).contains(&target) || (bank..=bank + 0xFFFF).contains(&target);
    if !in_bank && (0..=i64::from(cpu.max_address())).contains(&target) {
        return Err(format!(
            "{mnemonic}: branch target {} is in another bank than the instruction",
            address(target as u32)
        ));
    }
    let wrapped = (target & 0xFFFF) - (next & 0xFFFF);
    let around = [0, 0x1_0000, -0x1_0000]
        .into_iter()
        .filter(|_| in_bank)
        .map(|wrap| wrapped + wrap);
    target
        .checked_sub(next)
        .into_iter()
        .chain(around)
        .find(fits)
        .map(|d| d as i16)
        .ok_or_else(|| {
            let reach = if long { "-32768..=32767" } else { "-128..=127" };
            format!("{mnemonic}: branch target {target} is out of range ({reach} bytes)")
        })
}

/// Pass 2: emit the bytes of a planned instruction, validating operand
/// values against the planned mode. `operands` must be the text the plan
/// was made from, and `cpu` the level it was made for.
pub fn encode_instruction(
    cpu: Cpu,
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
        out.push(branch_offset(mnemonic, target, cpu, pc, plan.len, false, res)? as u8);
        return Ok(out);
    }
    if plan.mode == Mode::BlockMove {
        let (source, destination) = block_move_operands(mnemonic, operands)?;
        // Checked in the order written, encoded destination first.
        let source = block_move_bank(mnemonic, "source", source, res)?;
        out.push(block_move_bank(mnemonic, "destination", destination, res)?);
        out.push(source);
        return Ok(out);
    }
    let operand = shape_of(operands).map_err(|e| format!("{mnemonic}: {e}"))?;
    let expr = operand.shape.expr();
    let need = || expr.ok_or_else(|| format!("{mnemonic}: missing operand"));
    let word = |in_bank_zero: bool| {
        let forced = operand.forced == Some(Size::Absolute);
        // Name only the prefixes this operand can take.
        let hint = match plan.mode.sizes() {
            Some(([_, _, Some(long)], _)) if assembled_modes(cpu, mnemonic).contains_key(&long) => {
                "; `f:` makes it a long address, `a:` drops the bank"
            }
            Some(_) => "; `a:` drops the bank",
            None => "",
        };
        operand_u16(mnemonic, need()?, cpu, forced, in_bank_zero, hint, res)
    };
    match plan.mode {
        Mode::Implied | Mode::Accumulator | Mode::BitBranch | Mode::BlockMove => {}
        // One byte, or two for a 16-bit register: the plan has the length.
        Mode::Immediate | Mode::ImmediateM | Mode::ImmediateX if plan.len == 2 => {
            out.push(operand_u8(mnemonic, "immediate", need()?, res)?)
        }
        Mode::Immediate | Mode::ImmediateM | Mode::ImmediateX => {
            let v = eval_settled(need()?, res)?;
            let wide = u16::try_from(v).map_err(|_| {
                format!("{mnemonic}: immediate operand out of range: {v} (0..=65535)")
            })?;
            out.extend_from_slice(&wide.to_le_bytes());
        }
        Mode::Zeropage
        | Mode::ZeropageX
        | Mode::ZeropageY
        | Mode::IndexedIndirect
        | Mode::IndirectIndexed
        | Mode::ZeropageIndirect
        | Mode::IndirectLong
        | Mode::IndirectLongY => out.push(operand_u8(mnemonic, "zero-page", need()?, res)?),
        Mode::StackRelative | Mode::StackRelativeIndirectY => {
            out.push(operand_u8(mnemonic, "stack-relative", need()?, res)?)
        }
        Mode::Absolute | Mode::AbsoluteX | Mode::AbsoluteY | Mode::IndirectX => {
            out.extend_from_slice(&word(false)?.to_le_bytes())
        }
        Mode::Indirect | Mode::AbsoluteIndirectLong => {
            out.extend_from_slice(&word(true)?.to_le_bytes())
        }
        Mode::AbsoluteLong | Mode::AbsoluteLongX => {
            let v = eval_settled(need()?, res)?;
            if !(0..=0xFF_FFFF).contains(&v) {
                return Err(format!(
                    "{mnemonic}: address out of range: {v} (0..=16777215)"
                ));
            }
            out.extend_from_slice(&(v as u32).to_le_bytes()[..3]);
        }
        Mode::Relative => {
            out.push(branch_offset(mnemonic, need()?, cpu, pc, plan.len, false, res)? as u8)
        }
        Mode::RelativeLong => {
            let offset = branch_offset(mnemonic, need()?, cpu, pc, plan.len, true, res)?;
            out.extend_from_slice(&offset.to_le_bytes());
        }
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
        let plan = plan_instruction(cpu, Widths::default(), mnemonic, operands, &res)?;
        let bytes = encode_instruction(cpu, mnemonic, &plan, operands, pc, &res)?;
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
            plan_instruction(Cpu::M65C02, Widths::default(), mnemonic, operands, &res).unwrap()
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
        let bytes = encode_instruction(Cpu::M65C02, "lda", &plan("lda L"), "L", 0, &res).unwrap();
        assert_eq!(bytes, [0xAD, 0x12, 0x00]);

        // Unknown symbols and real arithmetic errors surface in pass 2.
        let e = asm(Cpu::M6502, "lda nope").unwrap_err();
        assert!(e.contains("undefined symbol"), "{e}");
        let zero: HashMap<String, i64> = [("L".to_string(), 0)].into_iter().collect();
        let res = SymResolver::new(&zero, false, 0);
        let e = encode_instruction(Cpu::M65C02, "lda", &plan("lda #100/L"), "#100/L", 0, &res)
            .unwrap_err();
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
        // `brk` may carry its signature byte, on every level.
        assert_eq!(asm(Cpu::M6502, "brk").unwrap(), [0x00]);
        assert_eq!(asm(Cpu::M6502, "brk 1").unwrap(), [0x00, 0x01]);
        assert_eq!(asm(Cpu::M65816, "brk #$ff").unwrap(), [0x00, 0xFF]);
        assert!(asm(Cpu::M6502, "brk 256").is_err());
        assert!(asm(Cpu::M6502, "brk $12,x").is_err());
        assert!(asm(Cpu::M6502, "brk a:$12").is_err());
        assert!(asm(Cpu::M6502, "lda").is_err());
    }

    #[test]
    fn modes_carry_the_canonical_opcode() {
        use mos65xx_core::opcodes::canonical_opcode;
        for cpu in [Cpu::M6502, Cpu::M65C02, Cpu::M6502X, Cpu::M65816] {
            for ins in TABLE[cpu as usize].iter().flatten() {
                let modes = modes_for(cpu, ins.mnemonic);
                for mode in ALL_MODES {
                    assert_eq!(
                        modes.get(&mode).copied(),
                        canonical_opcode(cpu, ins.mnemonic, mode),
                        "{cpu} {} {mode:?}",
                        ins.mnemonic
                    );
                }
            }
        }
        assert!(modes_for(Cpu::M6502, "jsl").is_empty());
    }

    const WIDE: Cpu = Cpu::M65816;

    /// Assemble on the 65816 with 16-bit registers as named.
    fn wide(a16: bool, x16: bool, text: &str) -> Result<Vec<u8>, String> {
        let (mnemonic, operands) = text.split_once(' ').unwrap_or((text, ""));
        let table = HashMap::new();
        let res = SymResolver::new(&table, false, 0);
        let plan = plan_instruction(WIDE, Widths { a16, x16 }, mnemonic, operands, &res)?;
        let bytes = encode_instruction(WIDE, mnemonic, &plan, operands, 0, &res)?;
        assert_eq!(bytes.len(), usize::from(plan.len), "{text}");
        Ok(bytes)
    }

    #[test]
    fn wide_forms() {
        let ok = |text: &str| asm(WIDE, text).unwrap();
        assert_eq!(ok("lda $123456"), [0xAF, 0x56, 0x34, 0x12]);
        assert_eq!(ok("lda $123456,x"), [0xBF, 0x56, 0x34, 0x12]);
        assert_eq!(ok("lda [$12]"), [0xA7, 0x12]);
        assert_eq!(ok("lda [ $12 ] , Y"), [0xB7, 0x12]);
        assert_eq!(ok("lda $12,s"), [0xA3, 0x12]);
        assert_eq!(ok("lda ($12,S),y"), [0xB3, 0x12]);
        assert_eq!(ok("jsl $123456"), [0x22, 0x56, 0x34, 0x12]);
        assert_eq!(ok("jsl $1234"), [0x22, 0x34, 0x12, 0x00]);
        assert_eq!(ok("jml $123456"), [0x5C, 0x56, 0x34, 0x12]);
        assert_eq!(ok("jml [$1234]"), [0xDC, 0x34, 0x12]);
        assert_eq!(ok("jsr ($1234,x)"), [0xFC, 0x34, 0x12]);
        assert_eq!(ok("pea $1234"), [0xF4, 0x34, 0x12]);
        assert_eq!(ok("pea $12"), [0xF4, 0x12, 0x00]);
        assert_eq!(ok("pei ($12)"), [0xD4, 0x12]);
        assert_eq!(ok("cop #$12"), [0x02, 0x12]);
        assert_eq!(ok("wdm #$12"), [0x42, 0x12]);
        assert_eq!(ok("cop $12"), [0x02, 0x12]);
        assert_eq!(ok("wdm $12"), [0x42, 0x12]);
        assert_eq!(ok("brk $12"), [0x00, 0x12]);
        // Any other immediate needs its `#`: `rep $30` is a typo.
        for text in ["rep $30", "sep $30"] {
            assert!(asm(WIDE, text).is_err(), "{text}");
        }
        assert!(asm(Cpu::M6502X, "anc $12").is_err());
        assert_eq!(asm(Cpu::M6502X, "anc #$12").unwrap(), [0x0B, 0x12]);
        assert_eq!(ok("jml ($1234)"), [0xDC, 0x34, 0x12]);
        assert_eq!(ok("xba"), [0xEB]);
        assert_eq!(ok("rtl"), [0x6B]);
        assert_eq!(ok("inc"), [0x1A]);
        // `JML` is `JMP` with a long target; either name assembles it.
        assert_eq!(ok("jmp $123456"), [0x5C, 0x56, 0x34, 0x12]);
        assert_eq!(ok("jmp [$1234]"), [0xDC, 0x34, 0x12]);
        assert_eq!(ok("jmp $1234"), [0x4C, 0x34, 0x12]);
        // The source bank is written first and encoded last.
        // `#` marks a bank byte; any other operand is an address whose
        // bank is meant, and has to have one.
        assert_eq!(ok("mvn #$7e,#$7f"), [0x54, 0x7F, 0x7E]);
        assert_eq!(ok("mvp #1, # 2"), [0x44, 0x02, 0x01]);
        assert_eq!(ok("mvn $7e2000,$7f0000"), [0x54, 0x7F, 0x7E]);
        assert_eq!(ok("mvn #$7e,$7f8000"), [0x54, 0x7F, 0x7E]);
        let e = asm(WIDE, "mvn $7e,$7f").unwrap_err();
        assert!(
            e.contains("address in bank zero") && e.contains("`#$7e`"),
            "{e}"
        );
        // Long branches reach the whole bank and wrap in it.
        assert_eq!(ok("brl *+3"), [0x82, 0x00, 0x00]);
        assert_eq!(ok("per *+$1234"), [0x62, 0x31, 0x12]);
        assert_eq!(ok("brl $ffff"), [0x82, 0xFC, 0xFF]);
        assert_eq!(ok("brl $8000"), [0x82, 0xFD, 0x7F]);
        for text in [
            "lda $123456,y",
            "lda [$12],x",
            "lda [$12,x]",
            "lda [$100]",
            "lda []",
            "lda ($12,s)",
            "lda ($12,s),x",
            "lda $100,s",
            "ldx $12,s",
            "jsl ($1234)",
            "jsr $123456",
            "lda $1000000",
            "mvn #$7e",
            "mvn #$7e,#$7f,#$80",
            "mvn #$100,#$7f",
            "mvn $1000000,#$7f",
            "mvn ,$7f",
            "mvn #,$7f",
            "brl $123456",
            "rmb0 $12",
            "bbr0 $12,*",
        ] {
            assert!(asm(WIDE, text).is_err(), "{text}");
        }
        // None of it exists on the 8-bit levels.
        for text in ["lda $12,s", "lda [$12]", "lda $123456", "jsl $1234", "xba"] {
            assert!(asm(Cpu::M65C02, text).is_err(), "{text}");
        }
    }

    #[test]
    fn immediates_follow_the_register_widths() {
        assert_eq!(wide(false, false, "lda #$12").unwrap(), [0xA9, 0x12]);
        assert!(wide(false, false, "lda #$1234").is_err());
        // The operands of a reference listing assembled for 16-bit
        // registers.
        for (text, bytes) in [
            ("adc #$1234", [0x69, 0x34, 0x12]),
            ("ora #$5678", [0x09, 0x78, 0x56]),
            ("cmp #$1234", [0xC9, 0x34, 0x12]),
            ("lda #$5678", [0xA9, 0x78, 0x56]),
            ("cpx #$1234", [0xE0, 0x34, 0x12]),
            ("ldy #$5678", [0xA0, 0x78, 0x56]),
            ("bit #$ABCD", [0x89, 0xCD, 0xAB]),
            ("bit $CDEF", [0x2C, 0xEF, 0xCD]),
        ] {
            assert_eq!(wide(true, true, text).unwrap(), bytes, "{text}");
        }
        // Each register class has its own width.
        assert_eq!(wide(true, false, "lda #$12").unwrap(), [0xA9, 0x12, 0x00]);
        assert_eq!(wide(true, false, "ldx #$12").unwrap(), [0xA2, 0x12]);
        assert!(wide(true, false, "ldx #$1234").is_err());
        assert_eq!(wide(false, true, "cpy #$1234").unwrap(), [0xC0, 0x34, 0x12]);
        assert!(wide(true, true, "lda #$10000").is_err());
        assert!(wide(true, true, "lda #-1").is_err());
        // These never follow a register.
        for (text, bytes) in [("rep #$30", [0xC2, 0x30]), ("sep #$20", [0xE2, 0x20])] {
            assert_eq!(wide(true, true, text).unwrap(), bytes);
        }
        assert!(wide(true, true, "rep #$100").is_err());
    }

    #[test]
    fn sizes_and_banks() {
        let at = |text: &str| assemble_at(WIDE, text, &HashMap::new(), 0x01_8000);
        let ok = |text: &str| at(text).unwrap();
        // In the bank of the instruction an address is absolute; in
        // another one it is long.
        assert_eq!(ok("lda $018123"), [0xAD, 0x23, 0x81]);
        assert_eq!(ok("lda $010012"), [0xAD, 0x12, 0x00]);
        assert_eq!(ok("lda $7e0012"), [0xAF, 0x12, 0x00, 0x7E]);
        assert_eq!(ok("lda $2100"), [0xAD, 0x00, 0x21]);
        assert_eq!(ok("lda $12"), [0xA5, 0x12]);
        assert_eq!(ok("stz $018123,x"), [0x9E, 0x23, 0x81]);
        assert_eq!(ok("jmp $018123"), [0x4C, 0x23, 0x81]);
        assert_eq!(ok("jsr $018123"), [0x20, 0x23, 0x81]);
        assert_eq!(ok("jmp $028123"), [0x5C, 0x23, 0x81, 0x02]);
        assert_eq!(ok("jmp ($018123,x)"), [0x7C, 0x23, 0x81]);
        assert_eq!(ok("pea $018123"), [0xF4, 0x23, 0x81]);
        // A prefix forces the size, whatever the value.
        assert_eq!(ok("lda f:$018123"), [0xAF, 0x23, 0x81, 0x01]);
        assert_eq!(ok("lda F: $12,x"), [0xBF, 0x12, 0x00, 0x00]);
        assert_eq!(ok("lda a:$12"), [0xAD, 0x12, 0x00]);
        assert_eq!(ok("lda a:$7e1234,y"), [0xB9, 0x34, 0x12]);
        assert_eq!(ok("lda z:$12"), [0xA5, 0x12]);
        assert_eq!(ok("jmp f:$018123"), [0x5C, 0x23, 0x81, 0x01]);
        for text in [
            // No long form to fall back on, and another bank.
            "stz $7e0000",
            "jsr $028123",
            "ldx $7e0000",
            // The vector of an indirect jump is read from bank zero.
            "jmp ($018123)",
            "jml [$018123]",
            "lda z:$100",
            "lda f:$12,y",
            "stz f:$12",
            "jsr z:$12",
            "lda x:$12",
            "lda a:",
        ] {
            assert!(at(text).is_err(), "{text}");
        }
        let e = at("stz $7e0000").unwrap_err();
        assert!(e.contains("another bank"), "{e}");
        // Branches stay in the bank; a 16-bit target means that bank.
        assert_eq!(ok("bne $018005"), [0xD0, 0x03]);
        assert_eq!(ok("bne $8005"), [0xD0, 0x03]);
        assert_eq!(ok("brl $010000"), [0x82, 0xFD, 0x7F]);
        // An address in another bank is no target, however near it is.
        let edge = |text: &str| assemble_at(WIDE, text, &HashMap::new(), 0x01_FFE0);
        for text in ["bne $020005", "brl $020005", "per $020005", "bne $028005"] {
            let e = edge(text).unwrap_err();
            assert!(e.contains("is in another bank"), "{text}: {e}");
        }
        let e = assemble_at(WIDE, "brl $01ff00", &HashMap::new(), 0x02_0000).unwrap_err();
        assert!(
            e.contains("branch target $01FF00 is in another bank"),
            "{e}"
        );
        assert_eq!(edge("bne $01ffe0").unwrap(), [0xD0, 0xFE]);
        // A size prefix is not for a branch.
        for text in ["bne f:$8010", "brl a:$018010", "bne z:$018010"] {
            assert!(at(text).unwrap_err().contains("takes no"), "{text}");
        }
        assert!(asm(Cpu::M6502, "bne a:*").is_err());
        // The hint names what the operand can take.
        let e = at("lda $028000,y").unwrap_err();
        assert!(e.contains("`a:` drops") && !e.contains("f:"), "{e}");
        let e = at("jmp ($028000,x)").unwrap_err();
        assert!(e.ends_with("than the instruction"), "{e}");
        let e = at("jmp ($018123)").unwrap_err();
        assert!(e.contains("read from bank zero"), "{e}");
        let low = |text: &str| assemble_at(WIDE, text, &HashMap::new(), 0x01_0000).unwrap();
        assert_eq!(low("bra $01ffff"), [0x80, 0xFD]);
        assert_eq!(low("bra *-1"), [0x80, 0xFD]);

        // The prefixes work on every level; a bank byte does not.
        assert_eq!(asm(Cpu::M6502, "lda a:$12").unwrap(), [0xAD, 0x12, 0x00]);
        assert_eq!(asm(Cpu::M6502, "lda A:$12,x").unwrap(), [0xBD, 0x12, 0x00]);
        assert_eq!(asm(Cpu::M6502, "ldx z:$12,y").unwrap(), [0xB6, 0x12]);
        assert!(asm(Cpu::M6502, "lda a:$123456").is_err());
        assert!(asm(Cpu::M6502, "lda f:$12").is_err());
        assert!(asm(Cpu::M6502, "jmp z:$12").is_err());
    }

    #[test]
    fn forward_references_on_the_wide_level() {
        let empty: HashMap<String, i64> = HashMap::new();
        let plan = |text: &str| {
            let (mnemonic, operands) = text.split_once(' ').unwrap();
            let res = SymResolver::new(&empty, true, 0x01_8000);
            plan_instruction(WIDE, Widths::default(), mnemonic, operands, &res).unwrap()
        };
        assert_eq!(plan("lda L").mode, Mode::Absolute);
        assert_eq!(plan("lda L,x").mode, Mode::AbsoluteX);
        assert_eq!(plan("jmp L").mode, Mode::Absolute);
        assert_eq!(plan("jsl L").mode, Mode::AbsoluteLong);
        assert_eq!(plan("lda f:L").mode, Mode::AbsoluteLong);
        assert_eq!(plan("lda z:L").mode, Mode::Zeropage);
        assert_eq!(plan("brl L").mode, Mode::RelativeLong);
        assert_eq!(plan("lda #L").len, 2);
        // Settled in the bank of the code, the absolute form holds it.
        let table: HashMap<String, i64> = [("L".to_string(), 0x01_9000)].into_iter().collect();
        let res = SymResolver::new(&table, false, 0x01_8000);
        let bytes = encode_instruction(WIDE, "lda", &plan("lda L"), "L", 0x01_8000, &res).unwrap();
        assert_eq!(bytes, [0xAD, 0x00, 0x90]);
        // In another bank it does not, and says what to write.
        let table: HashMap<String, i64> = [("L".to_string(), 0x02_9000)].into_iter().collect();
        let res = SymResolver::new(&table, false, 0x01_8000);
        let e = encode_instruction(WIDE, "lda", &plan("lda L"), "L", 0x01_8000, &res).unwrap_err();
        assert!(e.contains("another bank") && e.contains("f:"), "{e}");
    }

    /// A plan and operand text that do not belong together are an error,
    /// not a panic.
    #[test]
    fn mismatched_plan_is_an_error() {
        let table = HashMap::new();
        let res = SymResolver::new(&table, false, 0);
        let narrow = Widths::default();
        let plan = plan_instruction(Cpu::M6502, narrow, "lda", "#1", &res).unwrap();
        assert!(encode_instruction(Cpu::M6502, "lda", &plan, "", 0, &res).is_err());
        assert!(encode_instruction(Cpu::M6502, "lda", &plan, "a", 0, &res).is_err());
        let plan = plan_instruction(Cpu::M65C02, narrow, "bbr0", "1, *", &res).unwrap();
        assert!(encode_instruction(Cpu::M65C02, "bbr0", &plan, "1", 0, &res).is_err());
        let plan = plan_instruction(Cpu::M65816, narrow, "mvn", "#1, #2", &res).unwrap();
        assert!(encode_instruction(Cpu::M65816, "mvn", &plan, "1", 0, &res).is_err());
    }
}
