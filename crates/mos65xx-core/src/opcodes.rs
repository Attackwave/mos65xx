//! The 65xx opcode table: one 256-slot array per CPU level.
//!
//! Levels (see [`crate::cpu::Cpu`]):
//!
//! * `M6502` (151 opcodes): the documented NMOS 6502 set.
//! * `M65C02` (212 opcodes): the W65C02S set, including the Rockwell bit
//!   instructions and `STP`/`WAI`. It contains every `M6502` entry.
//! * `M6502X` (256 opcodes): the NMOS 6502 set plus its undocumented
//!   opcodes. It contains every `M6502` entry and assigns every slot.
//! * `M65816` (256 opcodes): the W65C816S set. It contains every `M65C02`
//!   entry except the bit instructions (`RMBn`, `SMBn`, `BBRn`, `BBSn`),
//!   whose slots hold the long and stack-relative forms.
//!
//! `M65C02` and `M6502X` disagree on most of the slots the base set leaves
//! open (`0x07` is `RMB0` on one and `SLO zp` on the other), so neither is a
//! subset of the other.
//!
//! Several undocumented opcodes share a mnemonic and mode (`JAM` has twelve
//! slots, `NOP` many); [`canonical_opcode`] names the one slot the assembler
//! emits. `JAM` is modelled as a 1-byte implied instruction.
//!
//! An instruction's length follows from its addressing mode (see
//! [`Mode::len`]) and, for the two immediate modes of the 65816 that are as
//! wide as a register, from the register widths in effect
//! ([`Mode::len_at`]). Both are known when the assembler lays a statement
//! out, which is why it needs no fixup pass.

use crate::cpu::Cpu;

/// Widths of the accumulator and of the index registers on the 65816:
/// the M and X flags of its status register, as the code at some place
/// assumes them. Every other CPU has 8-bit registers, the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Widths {
    /// The accumulator is 16 bits wide.
    pub a16: bool,
    /// The index registers are 16 bits wide.
    pub x16: bool,
}

impl Widths {
    /// The widths after `REP #mask` (`set` false) or `SEP #mask` (`set`
    /// true): bit 5 of the mask is the M flag, bit 4 the X flag, and a set
    /// flag means 8 bits.
    pub fn after(self, set: bool, mask: u8) -> Self {
        Widths {
            a16: if mask & 0x20 != 0 { !set } else { self.a16 },
            x16: if mask & 0x10 != 0 { !set } else { self.x16 },
        }
    }
}

/// The number of bytes of an address operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Size {
    /// One byte: a zero-page (direct-page) address.
    Direct = 0,
    /// Two bytes: an address within a bank.
    Absolute = 1,
    /// Three bytes: an address with its bank (65816).
    Long = 2,
}

impl Size {
    /// The prefix that forces this size in an operand: `z:`, `a:`, `f:`.
    pub fn prefix(self) -> &'static str {
        ["z:", "a:", "f:"][self as usize]
    }
}

/// The size the assembler gives an address operand of the known value
/// `value` in an instruction at `pc`, when nothing forces one. `has` tells
/// which sizes the instruction has in the operand form at hand, indexed by
/// [`Size`]; at least one has to exist.
///
/// A value below `$100` is a direct-page address, one up to `$FFFF` an
/// absolute one. A larger value carries a bank byte: in the bank of `pc`
/// it is still absolute, the address within that bank; in another bank it
/// is long. A size the instruction lacks falls to the next larger one,
/// then to the next smaller, and the value is range-checked against it
/// when it is encoded. The disassembler asks the same question to decide
/// whether an operand needs a size prefix to assemble back.
pub fn auto_size(value: i64, pc: u32, has: [bool; 3]) -> Size {
    let [direct, absolute, long] = has;
    let in_bank = value > 0xFFFF && value >> 16 == i64::from(pc >> 16);
    if direct && ((0..0x100).contains(&value) || !(absolute || long)) {
        Size::Direct
    } else if absolute && ((0..=0xFFFF).contains(&value) || in_bank || !long) {
        Size::Absolute
    } else if long {
        Size::Long
    } else {
        Size::Absolute
    }
}

/// Addressing modes of the 65xx family.
///
/// The mode determines the operand layout (how many operand bytes follow
/// the opcode byte) and with it the instruction length, so the table
/// stores no per-entry length of its own apart from the cached
/// [`Instruction::length`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// No operand (`BRK`, `PHX`, `NOP`).
    Implied,
    /// Operand is the accumulator (`ASL a`, `INC a` on the 65C02).
    Accumulator,
    /// 8-bit immediate operand (`LDA #$12`).
    Immediate,
    /// 8-bit zero-page address (`LDA $12`).
    Zeropage,
    /// Zero-page address plus X register (`LDA $12,X`).
    ZeropageX,
    /// Zero-page address plus Y register (`LDA $12,Y`).
    ZeropageY,
    /// 16-bit absolute address (`LDA $3456`).
    Absolute,
    /// Absolute address plus X register.
    AbsoluteX,
    /// Absolute address plus Y register.
    AbsoluteY,
    /// `(zp,X)` effective address, 8-bit base (`ORA ($12,X)`).
    IndexedIndirect,
    /// `(zp),Y` effective address, 8-bit base (`ORA ($12),Y`).
    IndirectIndexed,
    /// `(zp)` effective address, 8-bit base (`ORA ($12)`, 65C02).
    ZeropageIndirect,
    /// `JMP (abs)` vector indirection, 16-bit.
    Indirect,
    /// `JMP (abs,X)`, 16-bit (65C02).
    IndirectX,
    /// Signed 8-bit branch displacement from the end of the instruction.
    Relative,
    /// `BBRn`/`BBSn` (65C02): zero-page address plus branch displacement.
    BitBranch,
    /// Immediate operand as wide as the accumulator (65816: `LDA #`).
    ImmediateM,
    /// Immediate operand as wide as the index registers (65816: `LDX #`).
    ImmediateX,
    /// 24-bit address (`LDA $123456`, 65816).
    AbsoluteLong,
    /// 24-bit address plus X register (65816).
    AbsoluteLongX,
    /// `[dp]`: 24-bit effective address, 8-bit base (65816).
    IndirectLong,
    /// `[dp],Y` (65816).
    IndirectLongY,
    /// `JML [abs]`: 24-bit vector at a 16-bit address (65816).
    AbsoluteIndirectLong,
    /// `sr,S`: 8-bit offset from the stack pointer (65816).
    StackRelative,
    /// `(sr,S),Y` (65816).
    StackRelativeIndirectY,
    /// Signed 16-bit displacement from the end of the instruction (`BRL`,
    /// `PER`; 65816).
    RelativeLong,
    /// `MVN`/`MVP` (65816): source bank and destination bank. The
    /// destination is the first operand byte, the source the second.
    BlockMove,
}

impl Mode {
    /// Total instruction length in bytes (opcode byte included), with
    /// 8-bit registers.
    // An instruction is never empty, so there is no `is_empty` to pair
    // this with.
    #[allow(clippy::len_without_is_empty)]
    pub const fn len(self) -> u8 {
        match self {
            Mode::Implied | Mode::Accumulator => 1,
            Mode::Immediate
            | Mode::ImmediateM
            | Mode::ImmediateX
            | Mode::Zeropage
            | Mode::ZeropageX
            | Mode::ZeropageY
            | Mode::IndexedIndirect
            | Mode::IndirectIndexed
            | Mode::ZeropageIndirect
            | Mode::IndirectLong
            | Mode::IndirectLongY
            | Mode::StackRelative
            | Mode::StackRelativeIndirectY
            | Mode::Relative => 2,
            Mode::Absolute
            | Mode::AbsoluteX
            | Mode::AbsoluteY
            | Mode::Indirect
            | Mode::IndirectX
            | Mode::AbsoluteIndirectLong
            | Mode::RelativeLong
            | Mode::BlockMove
            | Mode::BitBranch => 3,
            Mode::AbsoluteLong | Mode::AbsoluteLongX => 4,
        }
    }

    /// Total instruction length with the register widths `widths`: an
    /// immediate operand for a 16-bit register is one byte longer.
    pub const fn len_at(self, widths: Widths) -> u8 {
        let wide = match self {
            Mode::ImmediateM => widths.a16,
            Mode::ImmediateX => widths.x16,
            _ => false,
        };
        self.len() + wide as u8
    }

    /// The direct-page, absolute and long variants of the operand form
    /// this mode belongs to (`expr`, `expr,x` or `expr,y`), indexed by
    /// [`Size`], and the size this mode is. `None` for a mode whose
    /// operand has one size only.
    pub const fn sizes(self) -> Option<([Option<Mode>; 3], Size)> {
        const PLAIN: [Option<Mode>; 3] = [
            Some(Mode::Zeropage),
            Some(Mode::Absolute),
            Some(Mode::AbsoluteLong),
        ];
        const X: [Option<Mode>; 3] = [
            Some(Mode::ZeropageX),
            Some(Mode::AbsoluteX),
            Some(Mode::AbsoluteLongX),
        ];
        const Y: [Option<Mode>; 3] = [Some(Mode::ZeropageY), Some(Mode::AbsoluteY), None];
        Some(match self {
            Mode::Zeropage => (PLAIN, Size::Direct),
            Mode::Absolute => (PLAIN, Size::Absolute),
            Mode::AbsoluteLong => (PLAIN, Size::Long),
            Mode::ZeropageX => (X, Size::Direct),
            Mode::AbsoluteX => (X, Size::Absolute),
            Mode::AbsoluteLongX => (X, Size::Long),
            Mode::ZeropageY => (Y, Size::Direct),
            Mode::AbsoluteY => (Y, Size::Absolute),
            _ => return None,
        })
    }
}

/// One decodable instruction: mnemonic plus addressing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instruction {
    /// Canonical lowercase mnemonic (`"lda"`, `"bbr0"`, ...).
    pub mnemonic: &'static str,
    pub mode: Mode,
    /// Cached value of [`Mode::len`]: the length with 8-bit registers.
    /// [`Mode::len_at`] gives the length for other register widths.
    pub length: u8,
}

const fn ins(mnemonic: &'static str, mode: Mode) -> Option<Instruction> {
    Some(Instruction {
        mnemonic,
        mode,
        length: mode.len(),
    })
}

const NO: Option<Instruction> = None;

/// 256-slot opcode table per CPU level; row index = [`Cpu`], column = opcode.
pub static TABLE: [[Option<Instruction>; 256]; 4] = [
    [
        /* M6502 */
        ins("brk", Mode::Implied),         /* $00 */
        ins("ora", Mode::IndexedIndirect), /* $01 */
        NO,                                /* $02 */
        NO,                                /* $03 */
        NO,                                /* $04 */
        ins("ora", Mode::Zeropage),        /* $05 */
        ins("asl", Mode::Zeropage),        /* $06 */
        NO,                                /* $07 */
        ins("php", Mode::Implied),         /* $08 */
        ins("ora", Mode::Immediate),       /* $09 */
        ins("asl", Mode::Accumulator),     /* $0a */
        NO,                                /* $0b */
        NO,                                /* $0c */
        ins("ora", Mode::Absolute),        /* $0d */
        ins("asl", Mode::Absolute),        /* $0e */
        NO,                                /* $0f */
        ins("bpl", Mode::Relative),        /* $10 */
        ins("ora", Mode::IndirectIndexed), /* $11 */
        NO,                                /* $12 */
        NO,                                /* $13 */
        NO,                                /* $14 */
        ins("ora", Mode::ZeropageX),       /* $15 */
        ins("asl", Mode::ZeropageX),       /* $16 */
        NO,                                /* $17 */
        ins("clc", Mode::Implied),         /* $18 */
        ins("ora", Mode::AbsoluteY),       /* $19 */
        NO,                                /* $1a */
        NO,                                /* $1b */
        NO,                                /* $1c */
        ins("ora", Mode::AbsoluteX),       /* $1d */
        ins("asl", Mode::AbsoluteX),       /* $1e */
        NO,                                /* $1f */
        ins("jsr", Mode::Absolute),        /* $20 */
        ins("and", Mode::IndexedIndirect), /* $21 */
        NO,                                /* $22 */
        NO,                                /* $23 */
        ins("bit", Mode::Zeropage),        /* $24 */
        ins("and", Mode::Zeropage),        /* $25 */
        ins("rol", Mode::Zeropage),        /* $26 */
        NO,                                /* $27 */
        ins("plp", Mode::Implied),         /* $28 */
        ins("and", Mode::Immediate),       /* $29 */
        ins("rol", Mode::Accumulator),     /* $2a */
        NO,                                /* $2b */
        ins("bit", Mode::Absolute),        /* $2c */
        ins("and", Mode::Absolute),        /* $2d */
        ins("rol", Mode::Absolute),        /* $2e */
        NO,                                /* $2f */
        ins("bmi", Mode::Relative),        /* $30 */
        ins("and", Mode::IndirectIndexed), /* $31 */
        NO,                                /* $32 */
        NO,                                /* $33 */
        NO,                                /* $34 */
        ins("and", Mode::ZeropageX),       /* $35 */
        ins("rol", Mode::ZeropageX),       /* $36 */
        NO,                                /* $37 */
        ins("sec", Mode::Implied),         /* $38 */
        ins("and", Mode::AbsoluteY),       /* $39 */
        NO,                                /* $3a */
        NO,                                /* $3b */
        NO,                                /* $3c */
        ins("and", Mode::AbsoluteX),       /* $3d */
        ins("rol", Mode::AbsoluteX),       /* $3e */
        NO,                                /* $3f */
        ins("rti", Mode::Implied),         /* $40 */
        ins("eor", Mode::IndexedIndirect), /* $41 */
        NO,                                /* $42 */
        NO,                                /* $43 */
        NO,                                /* $44 */
        ins("eor", Mode::Zeropage),        /* $45 */
        ins("lsr", Mode::Zeropage),        /* $46 */
        NO,                                /* $47 */
        ins("pha", Mode::Implied),         /* $48 */
        ins("eor", Mode::Immediate),       /* $49 */
        ins("lsr", Mode::Accumulator),     /* $4a */
        NO,                                /* $4b */
        ins("jmp", Mode::Absolute),        /* $4c */
        ins("eor", Mode::Absolute),        /* $4d */
        ins("lsr", Mode::Absolute),        /* $4e */
        NO,                                /* $4f */
        ins("bvc", Mode::Relative),        /* $50 */
        ins("eor", Mode::IndirectIndexed), /* $51 */
        NO,                                /* $52 */
        NO,                                /* $53 */
        NO,                                /* $54 */
        ins("eor", Mode::ZeropageX),       /* $55 */
        ins("lsr", Mode::ZeropageX),       /* $56 */
        NO,                                /* $57 */
        ins("cli", Mode::Implied),         /* $58 */
        ins("eor", Mode::AbsoluteY),       /* $59 */
        NO,                                /* $5a */
        NO,                                /* $5b */
        NO,                                /* $5c */
        ins("eor", Mode::AbsoluteX),       /* $5d */
        ins("lsr", Mode::AbsoluteX),       /* $5e */
        NO,                                /* $5f */
        ins("rts", Mode::Implied),         /* $60 */
        ins("adc", Mode::IndexedIndirect), /* $61 */
        NO,                                /* $62 */
        NO,                                /* $63 */
        NO,                                /* $64 */
        ins("adc", Mode::Zeropage),        /* $65 */
        ins("ror", Mode::Zeropage),        /* $66 */
        NO,                                /* $67 */
        ins("pla", Mode::Implied),         /* $68 */
        ins("adc", Mode::Immediate),       /* $69 */
        ins("ror", Mode::Accumulator),     /* $6a */
        NO,                                /* $6b */
        ins("jmp", Mode::Indirect),        /* $6c */
        ins("adc", Mode::Absolute),        /* $6d */
        ins("ror", Mode::Absolute),        /* $6e */
        NO,                                /* $6f */
        ins("bvs", Mode::Relative),        /* $70 */
        ins("adc", Mode::IndirectIndexed), /* $71 */
        NO,                                /* $72 */
        NO,                                /* $73 */
        NO,                                /* $74 */
        ins("adc", Mode::ZeropageX),       /* $75 */
        ins("ror", Mode::ZeropageX),       /* $76 */
        NO,                                /* $77 */
        ins("sei", Mode::Implied),         /* $78 */
        ins("adc", Mode::AbsoluteY),       /* $79 */
        NO,                                /* $7a */
        NO,                                /* $7b */
        NO,                                /* $7c */
        ins("adc", Mode::AbsoluteX),       /* $7d */
        ins("ror", Mode::AbsoluteX),       /* $7e */
        NO,                                /* $7f */
        NO,                                /* $80 */
        ins("sta", Mode::IndexedIndirect), /* $81 */
        NO,                                /* $82 */
        NO,                                /* $83 */
        ins("sty", Mode::Zeropage),        /* $84 */
        ins("sta", Mode::Zeropage),        /* $85 */
        ins("stx", Mode::Zeropage),        /* $86 */
        NO,                                /* $87 */
        ins("dey", Mode::Implied),         /* $88 */
        NO,                                /* $89 */
        ins("txa", Mode::Implied),         /* $8a */
        NO,                                /* $8b */
        ins("sty", Mode::Absolute),        /* $8c */
        ins("sta", Mode::Absolute),        /* $8d */
        ins("stx", Mode::Absolute),        /* $8e */
        NO,                                /* $8f */
        ins("bcc", Mode::Relative),        /* $90 */
        ins("sta", Mode::IndirectIndexed), /* $91 */
        NO,                                /* $92 */
        NO,                                /* $93 */
        ins("sty", Mode::ZeropageX),       /* $94 */
        ins("sta", Mode::ZeropageX),       /* $95 */
        ins("stx", Mode::ZeropageY),       /* $96 */
        NO,                                /* $97 */
        ins("tya", Mode::Implied),         /* $98 */
        ins("sta", Mode::AbsoluteY),       /* $99 */
        ins("txs", Mode::Implied),         /* $9a */
        NO,                                /* $9b */
        NO,                                /* $9c */
        ins("sta", Mode::AbsoluteX),       /* $9d */
        NO,                                /* $9e */
        NO,                                /* $9f */
        ins("ldy", Mode::Immediate),       /* $a0 */
        ins("lda", Mode::IndexedIndirect), /* $a1 */
        ins("ldx", Mode::Immediate),       /* $a2 */
        NO,                                /* $a3 */
        ins("ldy", Mode::Zeropage),        /* $a4 */
        ins("lda", Mode::Zeropage),        /* $a5 */
        ins("ldx", Mode::Zeropage),        /* $a6 */
        NO,                                /* $a7 */
        ins("tay", Mode::Implied),         /* $a8 */
        ins("lda", Mode::Immediate),       /* $a9 */
        ins("tax", Mode::Implied),         /* $aa */
        NO,                                /* $ab */
        ins("ldy", Mode::Absolute),        /* $ac */
        ins("lda", Mode::Absolute),        /* $ad */
        ins("ldx", Mode::Absolute),        /* $ae */
        NO,                                /* $af */
        ins("bcs", Mode::Relative),        /* $b0 */
        ins("lda", Mode::IndirectIndexed), /* $b1 */
        NO,                                /* $b2 */
        NO,                                /* $b3 */
        ins("ldy", Mode::ZeropageX),       /* $b4 */
        ins("lda", Mode::ZeropageX),       /* $b5 */
        ins("ldx", Mode::ZeropageY),       /* $b6 */
        NO,                                /* $b7 */
        ins("clv", Mode::Implied),         /* $b8 */
        ins("lda", Mode::AbsoluteY),       /* $b9 */
        ins("tsx", Mode::Implied),         /* $ba */
        NO,                                /* $bb */
        ins("ldy", Mode::AbsoluteX),       /* $bc */
        ins("lda", Mode::AbsoluteX),       /* $bd */
        ins("ldx", Mode::AbsoluteY),       /* $be */
        NO,                                /* $bf */
        ins("cpy", Mode::Immediate),       /* $c0 */
        ins("cmp", Mode::IndexedIndirect), /* $c1 */
        NO,                                /* $c2 */
        NO,                                /* $c3 */
        ins("cpy", Mode::Zeropage),        /* $c4 */
        ins("cmp", Mode::Zeropage),        /* $c5 */
        ins("dec", Mode::Zeropage),        /* $c6 */
        NO,                                /* $c7 */
        ins("iny", Mode::Implied),         /* $c8 */
        ins("cmp", Mode::Immediate),       /* $c9 */
        ins("dex", Mode::Implied),         /* $ca */
        NO,                                /* $cb */
        ins("cpy", Mode::Absolute),        /* $cc */
        ins("cmp", Mode::Absolute),        /* $cd */
        ins("dec", Mode::Absolute),        /* $ce */
        NO,                                /* $cf */
        ins("bne", Mode::Relative),        /* $d0 */
        ins("cmp", Mode::IndirectIndexed), /* $d1 */
        NO,                                /* $d2 */
        NO,                                /* $d3 */
        NO,                                /* $d4 */
        ins("cmp", Mode::ZeropageX),       /* $d5 */
        ins("dec", Mode::ZeropageX),       /* $d6 */
        NO,                                /* $d7 */
        ins("cld", Mode::Implied),         /* $d8 */
        ins("cmp", Mode::AbsoluteY),       /* $d9 */
        NO,                                /* $da */
        NO,                                /* $db */
        NO,                                /* $dc */
        ins("cmp", Mode::AbsoluteX),       /* $dd */
        ins("dec", Mode::AbsoluteX),       /* $de */
        NO,                                /* $df */
        ins("cpx", Mode::Immediate),       /* $e0 */
        ins("sbc", Mode::IndexedIndirect), /* $e1 */
        NO,                                /* $e2 */
        NO,                                /* $e3 */
        ins("cpx", Mode::Zeropage),        /* $e4 */
        ins("sbc", Mode::Zeropage),        /* $e5 */
        ins("inc", Mode::Zeropage),        /* $e6 */
        NO,                                /* $e7 */
        ins("inx", Mode::Implied),         /* $e8 */
        ins("sbc", Mode::Immediate),       /* $e9 */
        ins("nop", Mode::Implied),         /* $ea */
        NO,                                /* $eb */
        ins("cpx", Mode::Absolute),        /* $ec */
        ins("sbc", Mode::Absolute),        /* $ed */
        ins("inc", Mode::Absolute),        /* $ee */
        NO,                                /* $ef */
        ins("beq", Mode::Relative),        /* $f0 */
        ins("sbc", Mode::IndirectIndexed), /* $f1 */
        NO,                                /* $f2 */
        NO,                                /* $f3 */
        NO,                                /* $f4 */
        ins("sbc", Mode::ZeropageX),       /* $f5 */
        ins("inc", Mode::ZeropageX),       /* $f6 */
        NO,                                /* $f7 */
        ins("sed", Mode::Implied),         /* $f8 */
        ins("sbc", Mode::AbsoluteY),       /* $f9 */
        NO,                                /* $fa */
        NO,                                /* $fb */
        NO,                                /* $fc */
        ins("sbc", Mode::AbsoluteX),       /* $fd */
        ins("inc", Mode::AbsoluteX),       /* $fe */
        NO,                                /* $ff */
    ],
    [
        /* M65C02 */
        ins("brk", Mode::Implied),          /* $00 */
        ins("ora", Mode::IndexedIndirect),  /* $01 */
        NO,                                 /* $02 */
        NO,                                 /* $03 */
        ins("tsb", Mode::Zeropage),         /* $04 */
        ins("ora", Mode::Zeropage),         /* $05 */
        ins("asl", Mode::Zeropage),         /* $06 */
        ins("rmb0", Mode::Zeropage),        /* $07 */
        ins("php", Mode::Implied),          /* $08 */
        ins("ora", Mode::Immediate),        /* $09 */
        ins("asl", Mode::Accumulator),      /* $0a */
        NO,                                 /* $0b */
        ins("tsb", Mode::Absolute),         /* $0c */
        ins("ora", Mode::Absolute),         /* $0d */
        ins("asl", Mode::Absolute),         /* $0e */
        ins("bbr0", Mode::BitBranch),       /* $0f */
        ins("bpl", Mode::Relative),         /* $10 */
        ins("ora", Mode::IndirectIndexed),  /* $11 */
        ins("ora", Mode::ZeropageIndirect), /* $12 */
        NO,                                 /* $13 */
        ins("trb", Mode::Zeropage),         /* $14 */
        ins("ora", Mode::ZeropageX),        /* $15 */
        ins("asl", Mode::ZeropageX),        /* $16 */
        ins("rmb1", Mode::Zeropage),        /* $17 */
        ins("clc", Mode::Implied),          /* $18 */
        ins("ora", Mode::AbsoluteY),        /* $19 */
        ins("inc", Mode::Accumulator),      /* $1a */
        NO,                                 /* $1b */
        ins("trb", Mode::Absolute),         /* $1c */
        ins("ora", Mode::AbsoluteX),        /* $1d */
        ins("asl", Mode::AbsoluteX),        /* $1e */
        ins("bbr1", Mode::BitBranch),       /* $1f */
        ins("jsr", Mode::Absolute),         /* $20 */
        ins("and", Mode::IndexedIndirect),  /* $21 */
        NO,                                 /* $22 */
        NO,                                 /* $23 */
        ins("bit", Mode::Zeropage),         /* $24 */
        ins("and", Mode::Zeropage),         /* $25 */
        ins("rol", Mode::Zeropage),         /* $26 */
        ins("rmb2", Mode::Zeropage),        /* $27 */
        ins("plp", Mode::Implied),          /* $28 */
        ins("and", Mode::Immediate),        /* $29 */
        ins("rol", Mode::Accumulator),      /* $2a */
        NO,                                 /* $2b */
        ins("bit", Mode::Absolute),         /* $2c */
        ins("and", Mode::Absolute),         /* $2d */
        ins("rol", Mode::Absolute),         /* $2e */
        ins("bbr2", Mode::BitBranch),       /* $2f */
        ins("bmi", Mode::Relative),         /* $30 */
        ins("and", Mode::IndirectIndexed),  /* $31 */
        ins("and", Mode::ZeropageIndirect), /* $32 */
        NO,                                 /* $33 */
        ins("bit", Mode::ZeropageX),        /* $34 */
        ins("and", Mode::ZeropageX),        /* $35 */
        ins("rol", Mode::ZeropageX),        /* $36 */
        ins("rmb3", Mode::Zeropage),        /* $37 */
        ins("sec", Mode::Implied),          /* $38 */
        ins("and", Mode::AbsoluteY),        /* $39 */
        ins("dec", Mode::Accumulator),      /* $3a */
        NO,                                 /* $3b */
        ins("bit", Mode::AbsoluteX),        /* $3c */
        ins("and", Mode::AbsoluteX),        /* $3d */
        ins("rol", Mode::AbsoluteX),        /* $3e */
        ins("bbr3", Mode::BitBranch),       /* $3f */
        ins("rti", Mode::Implied),          /* $40 */
        ins("eor", Mode::IndexedIndirect),  /* $41 */
        NO,                                 /* $42 */
        NO,                                 /* $43 */
        NO,                                 /* $44 */
        ins("eor", Mode::Zeropage),         /* $45 */
        ins("lsr", Mode::Zeropage),         /* $46 */
        ins("rmb4", Mode::Zeropage),        /* $47 */
        ins("pha", Mode::Implied),          /* $48 */
        ins("eor", Mode::Immediate),        /* $49 */
        ins("lsr", Mode::Accumulator),      /* $4a */
        NO,                                 /* $4b */
        ins("jmp", Mode::Absolute),         /* $4c */
        ins("eor", Mode::Absolute),         /* $4d */
        ins("lsr", Mode::Absolute),         /* $4e */
        ins("bbr4", Mode::BitBranch),       /* $4f */
        ins("bvc", Mode::Relative),         /* $50 */
        ins("eor", Mode::IndirectIndexed),  /* $51 */
        ins("eor", Mode::ZeropageIndirect), /* $52 */
        NO,                                 /* $53 */
        NO,                                 /* $54 */
        ins("eor", Mode::ZeropageX),        /* $55 */
        ins("lsr", Mode::ZeropageX),        /* $56 */
        ins("rmb5", Mode::Zeropage),        /* $57 */
        ins("cli", Mode::Implied),          /* $58 */
        ins("eor", Mode::AbsoluteY),        /* $59 */
        ins("phy", Mode::Implied),          /* $5a */
        NO,                                 /* $5b */
        NO,                                 /* $5c */
        ins("eor", Mode::AbsoluteX),        /* $5d */
        ins("lsr", Mode::AbsoluteX),        /* $5e */
        ins("bbr5", Mode::BitBranch),       /* $5f */
        ins("rts", Mode::Implied),          /* $60 */
        ins("adc", Mode::IndexedIndirect),  /* $61 */
        NO,                                 /* $62 */
        NO,                                 /* $63 */
        ins("stz", Mode::Zeropage),         /* $64 */
        ins("adc", Mode::Zeropage),         /* $65 */
        ins("ror", Mode::Zeropage),         /* $66 */
        ins("rmb6", Mode::Zeropage),        /* $67 */
        ins("pla", Mode::Implied),          /* $68 */
        ins("adc", Mode::Immediate),        /* $69 */
        ins("ror", Mode::Accumulator),      /* $6a */
        NO,                                 /* $6b */
        ins("jmp", Mode::Indirect),         /* $6c */
        ins("adc", Mode::Absolute),         /* $6d */
        ins("ror", Mode::Absolute),         /* $6e */
        ins("bbr6", Mode::BitBranch),       /* $6f */
        ins("bvs", Mode::Relative),         /* $70 */
        ins("adc", Mode::IndirectIndexed),  /* $71 */
        ins("adc", Mode::ZeropageIndirect), /* $72 */
        NO,                                 /* $73 */
        ins("stz", Mode::ZeropageX),        /* $74 */
        ins("adc", Mode::ZeropageX),        /* $75 */
        ins("ror", Mode::ZeropageX),        /* $76 */
        ins("rmb7", Mode::Zeropage),        /* $77 */
        ins("sei", Mode::Implied),          /* $78 */
        ins("adc", Mode::AbsoluteY),        /* $79 */
        ins("ply", Mode::Implied),          /* $7a */
        NO,                                 /* $7b */
        ins("jmp", Mode::IndirectX),        /* $7c */
        ins("adc", Mode::AbsoluteX),        /* $7d */
        ins("ror", Mode::AbsoluteX),        /* $7e */
        ins("bbr7", Mode::BitBranch),       /* $7f */
        ins("bra", Mode::Relative),         /* $80 */
        ins("sta", Mode::IndexedIndirect),  /* $81 */
        NO,                                 /* $82 */
        NO,                                 /* $83 */
        ins("sty", Mode::Zeropage),         /* $84 */
        ins("sta", Mode::Zeropage),         /* $85 */
        ins("stx", Mode::Zeropage),         /* $86 */
        ins("smb0", Mode::Zeropage),        /* $87 */
        ins("dey", Mode::Implied),          /* $88 */
        ins("bit", Mode::Immediate),        /* $89 */
        ins("txa", Mode::Implied),          /* $8a */
        NO,                                 /* $8b */
        ins("sty", Mode::Absolute),         /* $8c */
        ins("sta", Mode::Absolute),         /* $8d */
        ins("stx", Mode::Absolute),         /* $8e */
        ins("bbs0", Mode::BitBranch),       /* $8f */
        ins("bcc", Mode::Relative),         /* $90 */
        ins("sta", Mode::IndirectIndexed),  /* $91 */
        ins("sta", Mode::ZeropageIndirect), /* $92 */
        NO,                                 /* $93 */
        ins("sty", Mode::ZeropageX),        /* $94 */
        ins("sta", Mode::ZeropageX),        /* $95 */
        ins("stx", Mode::ZeropageY),        /* $96 */
        ins("smb1", Mode::Zeropage),        /* $97 */
        ins("tya", Mode::Implied),          /* $98 */
        ins("sta", Mode::AbsoluteY),        /* $99 */
        ins("txs", Mode::Implied),          /* $9a */
        NO,                                 /* $9b */
        ins("stz", Mode::Absolute),         /* $9c */
        ins("sta", Mode::AbsoluteX),        /* $9d */
        ins("stz", Mode::AbsoluteX),        /* $9e */
        ins("bbs1", Mode::BitBranch),       /* $9f */
        ins("ldy", Mode::Immediate),        /* $a0 */
        ins("lda", Mode::IndexedIndirect),  /* $a1 */
        ins("ldx", Mode::Immediate),        /* $a2 */
        NO,                                 /* $a3 */
        ins("ldy", Mode::Zeropage),         /* $a4 */
        ins("lda", Mode::Zeropage),         /* $a5 */
        ins("ldx", Mode::Zeropage),         /* $a6 */
        ins("smb2", Mode::Zeropage),        /* $a7 */
        ins("tay", Mode::Implied),          /* $a8 */
        ins("lda", Mode::Immediate),        /* $a9 */
        ins("tax", Mode::Implied),          /* $aa */
        NO,                                 /* $ab */
        ins("ldy", Mode::Absolute),         /* $ac */
        ins("lda", Mode::Absolute),         /* $ad */
        ins("ldx", Mode::Absolute),         /* $ae */
        ins("bbs2", Mode::BitBranch),       /* $af */
        ins("bcs", Mode::Relative),         /* $b0 */
        ins("lda", Mode::IndirectIndexed),  /* $b1 */
        ins("lda", Mode::ZeropageIndirect), /* $b2 */
        NO,                                 /* $b3 */
        ins("ldy", Mode::ZeropageX),        /* $b4 */
        ins("lda", Mode::ZeropageX),        /* $b5 */
        ins("ldx", Mode::ZeropageY),        /* $b6 */
        ins("smb3", Mode::Zeropage),        /* $b7 */
        ins("clv", Mode::Implied),          /* $b8 */
        ins("lda", Mode::AbsoluteY),        /* $b9 */
        ins("tsx", Mode::Implied),          /* $ba */
        NO,                                 /* $bb */
        ins("ldy", Mode::AbsoluteX),        /* $bc */
        ins("lda", Mode::AbsoluteX),        /* $bd */
        ins("ldx", Mode::AbsoluteY),        /* $be */
        ins("bbs3", Mode::BitBranch),       /* $bf */
        ins("cpy", Mode::Immediate),        /* $c0 */
        ins("cmp", Mode::IndexedIndirect),  /* $c1 */
        NO,                                 /* $c2 */
        NO,                                 /* $c3 */
        ins("cpy", Mode::Zeropage),         /* $c4 */
        ins("cmp", Mode::Zeropage),         /* $c5 */
        ins("dec", Mode::Zeropage),         /* $c6 */
        ins("smb4", Mode::Zeropage),        /* $c7 */
        ins("iny", Mode::Implied),          /* $c8 */
        ins("cmp", Mode::Immediate),        /* $c9 */
        ins("dex", Mode::Implied),          /* $ca */
        ins("wai", Mode::Implied),          /* $cb */
        ins("cpy", Mode::Absolute),         /* $cc */
        ins("cmp", Mode::Absolute),         /* $cd */
        ins("dec", Mode::Absolute),         /* $ce */
        ins("bbs4", Mode::BitBranch),       /* $cf */
        ins("bne", Mode::Relative),         /* $d0 */
        ins("cmp", Mode::IndirectIndexed),  /* $d1 */
        ins("cmp", Mode::ZeropageIndirect), /* $d2 */
        NO,                                 /* $d3 */
        NO,                                 /* $d4 */
        ins("cmp", Mode::ZeropageX),        /* $d5 */
        ins("dec", Mode::ZeropageX),        /* $d6 */
        ins("smb5", Mode::Zeropage),        /* $d7 */
        ins("cld", Mode::Implied),          /* $d8 */
        ins("cmp", Mode::AbsoluteY),        /* $d9 */
        ins("phx", Mode::Implied),          /* $da */
        ins("stp", Mode::Implied),          /* $db */
        NO,                                 /* $dc */
        ins("cmp", Mode::AbsoluteX),        /* $dd */
        ins("dec", Mode::AbsoluteX),        /* $de */
        ins("bbs5", Mode::BitBranch),       /* $df */
        ins("cpx", Mode::Immediate),        /* $e0 */
        ins("sbc", Mode::IndexedIndirect),  /* $e1 */
        NO,                                 /* $e2 */
        NO,                                 /* $e3 */
        ins("cpx", Mode::Zeropage),         /* $e4 */
        ins("sbc", Mode::Zeropage),         /* $e5 */
        ins("inc", Mode::Zeropage),         /* $e6 */
        ins("smb6", Mode::Zeropage),        /* $e7 */
        ins("inx", Mode::Implied),          /* $e8 */
        ins("sbc", Mode::Immediate),        /* $e9 */
        ins("nop", Mode::Implied),          /* $ea */
        NO,                                 /* $eb */
        ins("cpx", Mode::Absolute),         /* $ec */
        ins("sbc", Mode::Absolute),         /* $ed */
        ins("inc", Mode::Absolute),         /* $ee */
        ins("bbs6", Mode::BitBranch),       /* $ef */
        ins("beq", Mode::Relative),         /* $f0 */
        ins("sbc", Mode::IndirectIndexed),  /* $f1 */
        ins("sbc", Mode::ZeropageIndirect), /* $f2 */
        NO,                                 /* $f3 */
        NO,                                 /* $f4 */
        ins("sbc", Mode::ZeropageX),        /* $f5 */
        ins("inc", Mode::ZeropageX),        /* $f6 */
        ins("smb7", Mode::Zeropage),        /* $f7 */
        ins("sed", Mode::Implied),          /* $f8 */
        ins("sbc", Mode::AbsoluteY),        /* $f9 */
        ins("plx", Mode::Implied),          /* $fa */
        NO,                                 /* $fb */
        NO,                                 /* $fc */
        ins("sbc", Mode::AbsoluteX),        /* $fd */
        ins("inc", Mode::AbsoluteX),        /* $fe */
        ins("bbs7", Mode::BitBranch),       /* $ff */
    ],
    [
        /* M6502X */
        ins("brk", Mode::Implied),         /* $00 */
        ins("ora", Mode::IndexedIndirect), /* $01 */
        ins("jam", Mode::Implied),         /* $02 */
        ins("slo", Mode::IndexedIndirect), /* $03 */
        ins("nop", Mode::Zeropage),        /* $04 */
        ins("ora", Mode::Zeropage),        /* $05 */
        ins("asl", Mode::Zeropage),        /* $06 */
        ins("slo", Mode::Zeropage),        /* $07 */
        ins("php", Mode::Implied),         /* $08 */
        ins("ora", Mode::Immediate),       /* $09 */
        ins("asl", Mode::Accumulator),     /* $0a */
        ins("anc", Mode::Immediate),       /* $0b */
        ins("nop", Mode::Absolute),        /* $0c */
        ins("ora", Mode::Absolute),        /* $0d */
        ins("asl", Mode::Absolute),        /* $0e */
        ins("slo", Mode::Absolute),        /* $0f */
        ins("bpl", Mode::Relative),        /* $10 */
        ins("ora", Mode::IndirectIndexed), /* $11 */
        ins("jam", Mode::Implied),         /* $12 */
        ins("slo", Mode::IndirectIndexed), /* $13 */
        ins("nop", Mode::ZeropageX),       /* $14 */
        ins("ora", Mode::ZeropageX),       /* $15 */
        ins("asl", Mode::ZeropageX),       /* $16 */
        ins("slo", Mode::ZeropageX),       /* $17 */
        ins("clc", Mode::Implied),         /* $18 */
        ins("ora", Mode::AbsoluteY),       /* $19 */
        ins("nop", Mode::Implied),         /* $1a */
        ins("slo", Mode::AbsoluteY),       /* $1b */
        ins("nop", Mode::AbsoluteX),       /* $1c */
        ins("ora", Mode::AbsoluteX),       /* $1d */
        ins("asl", Mode::AbsoluteX),       /* $1e */
        ins("slo", Mode::AbsoluteX),       /* $1f */
        ins("jsr", Mode::Absolute),        /* $20 */
        ins("and", Mode::IndexedIndirect), /* $21 */
        ins("jam", Mode::Implied),         /* $22 */
        ins("rla", Mode::IndexedIndirect), /* $23 */
        ins("bit", Mode::Zeropage),        /* $24 */
        ins("and", Mode::Zeropage),        /* $25 */
        ins("rol", Mode::Zeropage),        /* $26 */
        ins("rla", Mode::Zeropage),        /* $27 */
        ins("plp", Mode::Implied),         /* $28 */
        ins("and", Mode::Immediate),       /* $29 */
        ins("rol", Mode::Accumulator),     /* $2a */
        ins("anc", Mode::Immediate),       /* $2b */
        ins("bit", Mode::Absolute),        /* $2c */
        ins("and", Mode::Absolute),        /* $2d */
        ins("rol", Mode::Absolute),        /* $2e */
        ins("rla", Mode::Absolute),        /* $2f */
        ins("bmi", Mode::Relative),        /* $30 */
        ins("and", Mode::IndirectIndexed), /* $31 */
        ins("jam", Mode::Implied),         /* $32 */
        ins("rla", Mode::IndirectIndexed), /* $33 */
        ins("nop", Mode::ZeropageX),       /* $34 */
        ins("and", Mode::ZeropageX),       /* $35 */
        ins("rol", Mode::ZeropageX),       /* $36 */
        ins("rla", Mode::ZeropageX),       /* $37 */
        ins("sec", Mode::Implied),         /* $38 */
        ins("and", Mode::AbsoluteY),       /* $39 */
        ins("nop", Mode::Implied),         /* $3a */
        ins("rla", Mode::AbsoluteY),       /* $3b */
        ins("nop", Mode::AbsoluteX),       /* $3c */
        ins("and", Mode::AbsoluteX),       /* $3d */
        ins("rol", Mode::AbsoluteX),       /* $3e */
        ins("rla", Mode::AbsoluteX),       /* $3f */
        ins("rti", Mode::Implied),         /* $40 */
        ins("eor", Mode::IndexedIndirect), /* $41 */
        ins("jam", Mode::Implied),         /* $42 */
        ins("sre", Mode::IndexedIndirect), /* $43 */
        ins("nop", Mode::Zeropage),        /* $44 */
        ins("eor", Mode::Zeropage),        /* $45 */
        ins("lsr", Mode::Zeropage),        /* $46 */
        ins("sre", Mode::Zeropage),        /* $47 */
        ins("pha", Mode::Implied),         /* $48 */
        ins("eor", Mode::Immediate),       /* $49 */
        ins("lsr", Mode::Accumulator),     /* $4a */
        ins("alr", Mode::Immediate),       /* $4b */
        ins("jmp", Mode::Absolute),        /* $4c */
        ins("eor", Mode::Absolute),        /* $4d */
        ins("lsr", Mode::Absolute),        /* $4e */
        ins("sre", Mode::Absolute),        /* $4f */
        ins("bvc", Mode::Relative),        /* $50 */
        ins("eor", Mode::IndirectIndexed), /* $51 */
        ins("jam", Mode::Implied),         /* $52 */
        ins("sre", Mode::IndirectIndexed), /* $53 */
        ins("nop", Mode::ZeropageX),       /* $54 */
        ins("eor", Mode::ZeropageX),       /* $55 */
        ins("lsr", Mode::ZeropageX),       /* $56 */
        ins("sre", Mode::ZeropageX),       /* $57 */
        ins("cli", Mode::Implied),         /* $58 */
        ins("eor", Mode::AbsoluteY),       /* $59 */
        ins("nop", Mode::Implied),         /* $5a */
        ins("sre", Mode::AbsoluteY),       /* $5b */
        ins("nop", Mode::AbsoluteX),       /* $5c */
        ins("eor", Mode::AbsoluteX),       /* $5d */
        ins("lsr", Mode::AbsoluteX),       /* $5e */
        ins("sre", Mode::AbsoluteX),       /* $5f */
        ins("rts", Mode::Implied),         /* $60 */
        ins("adc", Mode::IndexedIndirect), /* $61 */
        ins("jam", Mode::Implied),         /* $62 */
        ins("rra", Mode::IndexedIndirect), /* $63 */
        ins("nop", Mode::Zeropage),        /* $64 */
        ins("adc", Mode::Zeropage),        /* $65 */
        ins("ror", Mode::Zeropage),        /* $66 */
        ins("rra", Mode::Zeropage),        /* $67 */
        ins("pla", Mode::Implied),         /* $68 */
        ins("adc", Mode::Immediate),       /* $69 */
        ins("ror", Mode::Accumulator),     /* $6a */
        ins("arr", Mode::Immediate),       /* $6b */
        ins("jmp", Mode::Indirect),        /* $6c */
        ins("adc", Mode::Absolute),        /* $6d */
        ins("ror", Mode::Absolute),        /* $6e */
        ins("rra", Mode::Absolute),        /* $6f */
        ins("bvs", Mode::Relative),        /* $70 */
        ins("adc", Mode::IndirectIndexed), /* $71 */
        ins("jam", Mode::Implied),         /* $72 */
        ins("rra", Mode::IndirectIndexed), /* $73 */
        ins("nop", Mode::ZeropageX),       /* $74 */
        ins("adc", Mode::ZeropageX),       /* $75 */
        ins("ror", Mode::ZeropageX),       /* $76 */
        ins("rra", Mode::ZeropageX),       /* $77 */
        ins("sei", Mode::Implied),         /* $78 */
        ins("adc", Mode::AbsoluteY),       /* $79 */
        ins("nop", Mode::Implied),         /* $7a */
        ins("rra", Mode::AbsoluteY),       /* $7b */
        ins("nop", Mode::AbsoluteX),       /* $7c */
        ins("adc", Mode::AbsoluteX),       /* $7d */
        ins("ror", Mode::AbsoluteX),       /* $7e */
        ins("rra", Mode::AbsoluteX),       /* $7f */
        ins("nop", Mode::Immediate),       /* $80 */
        ins("sta", Mode::IndexedIndirect), /* $81 */
        ins("nop", Mode::Immediate),       /* $82 */
        ins("sax", Mode::IndexedIndirect), /* $83 */
        ins("sty", Mode::Zeropage),        /* $84 */
        ins("sta", Mode::Zeropage),        /* $85 */
        ins("stx", Mode::Zeropage),        /* $86 */
        ins("sax", Mode::Zeropage),        /* $87 */
        ins("dey", Mode::Implied),         /* $88 */
        ins("nop", Mode::Immediate),       /* $89 */
        ins("txa", Mode::Implied),         /* $8a */
        ins("ane", Mode::Immediate),       /* $8b */
        ins("sty", Mode::Absolute),        /* $8c */
        ins("sta", Mode::Absolute),        /* $8d */
        ins("stx", Mode::Absolute),        /* $8e */
        ins("sax", Mode::Absolute),        /* $8f */
        ins("bcc", Mode::Relative),        /* $90 */
        ins("sta", Mode::IndirectIndexed), /* $91 */
        ins("jam", Mode::Implied),         /* $92 */
        ins("sha", Mode::IndirectIndexed), /* $93 */
        ins("sty", Mode::ZeropageX),       /* $94 */
        ins("sta", Mode::ZeropageX),       /* $95 */
        ins("stx", Mode::ZeropageY),       /* $96 */
        ins("sax", Mode::ZeropageY),       /* $97 */
        ins("tya", Mode::Implied),         /* $98 */
        ins("sta", Mode::AbsoluteY),       /* $99 */
        ins("txs", Mode::Implied),         /* $9a */
        ins("tas", Mode::AbsoluteY),       /* $9b */
        ins("shy", Mode::AbsoluteX),       /* $9c */
        ins("sta", Mode::AbsoluteX),       /* $9d */
        ins("shx", Mode::AbsoluteY),       /* $9e */
        ins("sha", Mode::AbsoluteY),       /* $9f */
        ins("ldy", Mode::Immediate),       /* $a0 */
        ins("lda", Mode::IndexedIndirect), /* $a1 */
        ins("ldx", Mode::Immediate),       /* $a2 */
        ins("lax", Mode::IndexedIndirect), /* $a3 */
        ins("ldy", Mode::Zeropage),        /* $a4 */
        ins("lda", Mode::Zeropage),        /* $a5 */
        ins("ldx", Mode::Zeropage),        /* $a6 */
        ins("lax", Mode::Zeropage),        /* $a7 */
        ins("tay", Mode::Implied),         /* $a8 */
        ins("lda", Mode::Immediate),       /* $a9 */
        ins("tax", Mode::Implied),         /* $aa */
        ins("lax", Mode::Immediate),       /* $ab */
        ins("ldy", Mode::Absolute),        /* $ac */
        ins("lda", Mode::Absolute),        /* $ad */
        ins("ldx", Mode::Absolute),        /* $ae */
        ins("lax", Mode::Absolute),        /* $af */
        ins("bcs", Mode::Relative),        /* $b0 */
        ins("lda", Mode::IndirectIndexed), /* $b1 */
        ins("jam", Mode::Implied),         /* $b2 */
        ins("lax", Mode::IndirectIndexed), /* $b3 */
        ins("ldy", Mode::ZeropageX),       /* $b4 */
        ins("lda", Mode::ZeropageX),       /* $b5 */
        ins("ldx", Mode::ZeropageY),       /* $b6 */
        ins("lax", Mode::ZeropageY),       /* $b7 */
        ins("clv", Mode::Implied),         /* $b8 */
        ins("lda", Mode::AbsoluteY),       /* $b9 */
        ins("tsx", Mode::Implied),         /* $ba */
        ins("las", Mode::AbsoluteY),       /* $bb */
        ins("ldy", Mode::AbsoluteX),       /* $bc */
        ins("lda", Mode::AbsoluteX),       /* $bd */
        ins("ldx", Mode::AbsoluteY),       /* $be */
        ins("lax", Mode::AbsoluteY),       /* $bf */
        ins("cpy", Mode::Immediate),       /* $c0 */
        ins("cmp", Mode::IndexedIndirect), /* $c1 */
        ins("nop", Mode::Immediate),       /* $c2 */
        ins("dcp", Mode::IndexedIndirect), /* $c3 */
        ins("cpy", Mode::Zeropage),        /* $c4 */
        ins("cmp", Mode::Zeropage),        /* $c5 */
        ins("dec", Mode::Zeropage),        /* $c6 */
        ins("dcp", Mode::Zeropage),        /* $c7 */
        ins("iny", Mode::Implied),         /* $c8 */
        ins("cmp", Mode::Immediate),       /* $c9 */
        ins("dex", Mode::Implied),         /* $ca */
        ins("axs", Mode::Immediate),       /* $cb */
        ins("cpy", Mode::Absolute),        /* $cc */
        ins("cmp", Mode::Absolute),        /* $cd */
        ins("dec", Mode::Absolute),        /* $ce */
        ins("dcp", Mode::Absolute),        /* $cf */
        ins("bne", Mode::Relative),        /* $d0 */
        ins("cmp", Mode::IndirectIndexed), /* $d1 */
        ins("jam", Mode::Implied),         /* $d2 */
        ins("dcp", Mode::IndirectIndexed), /* $d3 */
        ins("nop", Mode::ZeropageX),       /* $d4 */
        ins("cmp", Mode::ZeropageX),       /* $d5 */
        ins("dec", Mode::ZeropageX),       /* $d6 */
        ins("dcp", Mode::ZeropageX),       /* $d7 */
        ins("cld", Mode::Implied),         /* $d8 */
        ins("cmp", Mode::AbsoluteY),       /* $d9 */
        ins("nop", Mode::Implied),         /* $da */
        ins("dcp", Mode::AbsoluteY),       /* $db */
        ins("nop", Mode::AbsoluteX),       /* $dc */
        ins("cmp", Mode::AbsoluteX),       /* $dd */
        ins("dec", Mode::AbsoluteX),       /* $de */
        ins("dcp", Mode::AbsoluteX),       /* $df */
        ins("cpx", Mode::Immediate),       /* $e0 */
        ins("sbc", Mode::IndexedIndirect), /* $e1 */
        ins("nop", Mode::Immediate),       /* $e2 */
        ins("isc", Mode::IndexedIndirect), /* $e3 */
        ins("cpx", Mode::Zeropage),        /* $e4 */
        ins("sbc", Mode::Zeropage),        /* $e5 */
        ins("inc", Mode::Zeropage),        /* $e6 */
        ins("isc", Mode::Zeropage),        /* $e7 */
        ins("inx", Mode::Implied),         /* $e8 */
        ins("sbc", Mode::Immediate),       /* $e9 */
        ins("nop", Mode::Implied),         /* $ea */
        ins("sbc", Mode::Immediate),       /* $eb */
        ins("cpx", Mode::Absolute),        /* $ec */
        ins("sbc", Mode::Absolute),        /* $ed */
        ins("inc", Mode::Absolute),        /* $ee */
        ins("isc", Mode::Absolute),        /* $ef */
        ins("beq", Mode::Relative),        /* $f0 */
        ins("sbc", Mode::IndirectIndexed), /* $f1 */
        ins("jam", Mode::Implied),         /* $f2 */
        ins("isc", Mode::IndirectIndexed), /* $f3 */
        ins("nop", Mode::ZeropageX),       /* $f4 */
        ins("sbc", Mode::ZeropageX),       /* $f5 */
        ins("inc", Mode::ZeropageX),       /* $f6 */
        ins("isc", Mode::ZeropageX),       /* $f7 */
        ins("sed", Mode::Implied),         /* $f8 */
        ins("sbc", Mode::AbsoluteY),       /* $f9 */
        ins("nop", Mode::Implied),         /* $fa */
        ins("isc", Mode::AbsoluteY),       /* $fb */
        ins("nop", Mode::AbsoluteX),       /* $fc */
        ins("sbc", Mode::AbsoluteX),       /* $fd */
        ins("inc", Mode::AbsoluteX),       /* $fe */
        ins("isc", Mode::AbsoluteX),       /* $ff */
    ],
    [
        /* M65816 */
        ins("brk", Mode::Implied),                /* $00 */
        ins("ora", Mode::IndexedIndirect),        /* $01 */
        ins("cop", Mode::Immediate),              /* $02 */
        ins("ora", Mode::StackRelative),          /* $03 */
        ins("tsb", Mode::Zeropage),               /* $04 */
        ins("ora", Mode::Zeropage),               /* $05 */
        ins("asl", Mode::Zeropage),               /* $06 */
        ins("ora", Mode::IndirectLong),           /* $07 */
        ins("php", Mode::Implied),                /* $08 */
        ins("ora", Mode::ImmediateM),             /* $09 */
        ins("asl", Mode::Accumulator),            /* $0a */
        ins("phd", Mode::Implied),                /* $0b */
        ins("tsb", Mode::Absolute),               /* $0c */
        ins("ora", Mode::Absolute),               /* $0d */
        ins("asl", Mode::Absolute),               /* $0e */
        ins("ora", Mode::AbsoluteLong),           /* $0f */
        ins("bpl", Mode::Relative),               /* $10 */
        ins("ora", Mode::IndirectIndexed),        /* $11 */
        ins("ora", Mode::ZeropageIndirect),       /* $12 */
        ins("ora", Mode::StackRelativeIndirectY), /* $13 */
        ins("trb", Mode::Zeropage),               /* $14 */
        ins("ora", Mode::ZeropageX),              /* $15 */
        ins("asl", Mode::ZeropageX),              /* $16 */
        ins("ora", Mode::IndirectLongY),          /* $17 */
        ins("clc", Mode::Implied),                /* $18 */
        ins("ora", Mode::AbsoluteY),              /* $19 */
        ins("inc", Mode::Accumulator),            /* $1a */
        ins("tcs", Mode::Implied),                /* $1b */
        ins("trb", Mode::Absolute),               /* $1c */
        ins("ora", Mode::AbsoluteX),              /* $1d */
        ins("asl", Mode::AbsoluteX),              /* $1e */
        ins("ora", Mode::AbsoluteLongX),          /* $1f */
        ins("jsr", Mode::Absolute),               /* $20 */
        ins("and", Mode::IndexedIndirect),        /* $21 */
        ins("jsl", Mode::AbsoluteLong),           /* $22 */
        ins("and", Mode::StackRelative),          /* $23 */
        ins("bit", Mode::Zeropage),               /* $24 */
        ins("and", Mode::Zeropage),               /* $25 */
        ins("rol", Mode::Zeropage),               /* $26 */
        ins("and", Mode::IndirectLong),           /* $27 */
        ins("plp", Mode::Implied),                /* $28 */
        ins("and", Mode::ImmediateM),             /* $29 */
        ins("rol", Mode::Accumulator),            /* $2a */
        ins("pld", Mode::Implied),                /* $2b */
        ins("bit", Mode::Absolute),               /* $2c */
        ins("and", Mode::Absolute),               /* $2d */
        ins("rol", Mode::Absolute),               /* $2e */
        ins("and", Mode::AbsoluteLong),           /* $2f */
        ins("bmi", Mode::Relative),               /* $30 */
        ins("and", Mode::IndirectIndexed),        /* $31 */
        ins("and", Mode::ZeropageIndirect),       /* $32 */
        ins("and", Mode::StackRelativeIndirectY), /* $33 */
        ins("bit", Mode::ZeropageX),              /* $34 */
        ins("and", Mode::ZeropageX),              /* $35 */
        ins("rol", Mode::ZeropageX),              /* $36 */
        ins("and", Mode::IndirectLongY),          /* $37 */
        ins("sec", Mode::Implied),                /* $38 */
        ins("and", Mode::AbsoluteY),              /* $39 */
        ins("dec", Mode::Accumulator),            /* $3a */
        ins("tsc", Mode::Implied),                /* $3b */
        ins("bit", Mode::AbsoluteX),              /* $3c */
        ins("and", Mode::AbsoluteX),              /* $3d */
        ins("rol", Mode::AbsoluteX),              /* $3e */
        ins("and", Mode::AbsoluteLongX),          /* $3f */
        ins("rti", Mode::Implied),                /* $40 */
        ins("eor", Mode::IndexedIndirect),        /* $41 */
        ins("wdm", Mode::Immediate),              /* $42 */
        ins("eor", Mode::StackRelative),          /* $43 */
        ins("mvp", Mode::BlockMove),              /* $44 */
        ins("eor", Mode::Zeropage),               /* $45 */
        ins("lsr", Mode::Zeropage),               /* $46 */
        ins("eor", Mode::IndirectLong),           /* $47 */
        ins("pha", Mode::Implied),                /* $48 */
        ins("eor", Mode::ImmediateM),             /* $49 */
        ins("lsr", Mode::Accumulator),            /* $4a */
        ins("phk", Mode::Implied),                /* $4b */
        ins("jmp", Mode::Absolute),               /* $4c */
        ins("eor", Mode::Absolute),               /* $4d */
        ins("lsr", Mode::Absolute),               /* $4e */
        ins("eor", Mode::AbsoluteLong),           /* $4f */
        ins("bvc", Mode::Relative),               /* $50 */
        ins("eor", Mode::IndirectIndexed),        /* $51 */
        ins("eor", Mode::ZeropageIndirect),       /* $52 */
        ins("eor", Mode::StackRelativeIndirectY), /* $53 */
        ins("mvn", Mode::BlockMove),              /* $54 */
        ins("eor", Mode::ZeropageX),              /* $55 */
        ins("lsr", Mode::ZeropageX),              /* $56 */
        ins("eor", Mode::IndirectLongY),          /* $57 */
        ins("cli", Mode::Implied),                /* $58 */
        ins("eor", Mode::AbsoluteY),              /* $59 */
        ins("phy", Mode::Implied),                /* $5a */
        ins("tcd", Mode::Implied),                /* $5b */
        ins("jml", Mode::AbsoluteLong),           /* $5c */
        ins("eor", Mode::AbsoluteX),              /* $5d */
        ins("lsr", Mode::AbsoluteX),              /* $5e */
        ins("eor", Mode::AbsoluteLongX),          /* $5f */
        ins("rts", Mode::Implied),                /* $60 */
        ins("adc", Mode::IndexedIndirect),        /* $61 */
        ins("per", Mode::RelativeLong),           /* $62 */
        ins("adc", Mode::StackRelative),          /* $63 */
        ins("stz", Mode::Zeropage),               /* $64 */
        ins("adc", Mode::Zeropage),               /* $65 */
        ins("ror", Mode::Zeropage),               /* $66 */
        ins("adc", Mode::IndirectLong),           /* $67 */
        ins("pla", Mode::Implied),                /* $68 */
        ins("adc", Mode::ImmediateM),             /* $69 */
        ins("ror", Mode::Accumulator),            /* $6a */
        ins("rtl", Mode::Implied),                /* $6b */
        ins("jmp", Mode::Indirect),               /* $6c */
        ins("adc", Mode::Absolute),               /* $6d */
        ins("ror", Mode::Absolute),               /* $6e */
        ins("adc", Mode::AbsoluteLong),           /* $6f */
        ins("bvs", Mode::Relative),               /* $70 */
        ins("adc", Mode::IndirectIndexed),        /* $71 */
        ins("adc", Mode::ZeropageIndirect),       /* $72 */
        ins("adc", Mode::StackRelativeIndirectY), /* $73 */
        ins("stz", Mode::ZeropageX),              /* $74 */
        ins("adc", Mode::ZeropageX),              /* $75 */
        ins("ror", Mode::ZeropageX),              /* $76 */
        ins("adc", Mode::IndirectLongY),          /* $77 */
        ins("sei", Mode::Implied),                /* $78 */
        ins("adc", Mode::AbsoluteY),              /* $79 */
        ins("ply", Mode::Implied),                /* $7a */
        ins("tdc", Mode::Implied),                /* $7b */
        ins("jmp", Mode::IndirectX),              /* $7c */
        ins("adc", Mode::AbsoluteX),              /* $7d */
        ins("ror", Mode::AbsoluteX),              /* $7e */
        ins("adc", Mode::AbsoluteLongX),          /* $7f */
        ins("bra", Mode::Relative),               /* $80 */
        ins("sta", Mode::IndexedIndirect),        /* $81 */
        ins("brl", Mode::RelativeLong),           /* $82 */
        ins("sta", Mode::StackRelative),          /* $83 */
        ins("sty", Mode::Zeropage),               /* $84 */
        ins("sta", Mode::Zeropage),               /* $85 */
        ins("stx", Mode::Zeropage),               /* $86 */
        ins("sta", Mode::IndirectLong),           /* $87 */
        ins("dey", Mode::Implied),                /* $88 */
        ins("bit", Mode::ImmediateM),             /* $89 */
        ins("txa", Mode::Implied),                /* $8a */
        ins("phb", Mode::Implied),                /* $8b */
        ins("sty", Mode::Absolute),               /* $8c */
        ins("sta", Mode::Absolute),               /* $8d */
        ins("stx", Mode::Absolute),               /* $8e */
        ins("sta", Mode::AbsoluteLong),           /* $8f */
        ins("bcc", Mode::Relative),               /* $90 */
        ins("sta", Mode::IndirectIndexed),        /* $91 */
        ins("sta", Mode::ZeropageIndirect),       /* $92 */
        ins("sta", Mode::StackRelativeIndirectY), /* $93 */
        ins("sty", Mode::ZeropageX),              /* $94 */
        ins("sta", Mode::ZeropageX),              /* $95 */
        ins("stx", Mode::ZeropageY),              /* $96 */
        ins("sta", Mode::IndirectLongY),          /* $97 */
        ins("tya", Mode::Implied),                /* $98 */
        ins("sta", Mode::AbsoluteY),              /* $99 */
        ins("txs", Mode::Implied),                /* $9a */
        ins("txy", Mode::Implied),                /* $9b */
        ins("stz", Mode::Absolute),               /* $9c */
        ins("sta", Mode::AbsoluteX),              /* $9d */
        ins("stz", Mode::AbsoluteX),              /* $9e */
        ins("sta", Mode::AbsoluteLongX),          /* $9f */
        ins("ldy", Mode::ImmediateX),             /* $a0 */
        ins("lda", Mode::IndexedIndirect),        /* $a1 */
        ins("ldx", Mode::ImmediateX),             /* $a2 */
        ins("lda", Mode::StackRelative),          /* $a3 */
        ins("ldy", Mode::Zeropage),               /* $a4 */
        ins("lda", Mode::Zeropage),               /* $a5 */
        ins("ldx", Mode::Zeropage),               /* $a6 */
        ins("lda", Mode::IndirectLong),           /* $a7 */
        ins("tay", Mode::Implied),                /* $a8 */
        ins("lda", Mode::ImmediateM),             /* $a9 */
        ins("tax", Mode::Implied),                /* $aa */
        ins("plb", Mode::Implied),                /* $ab */
        ins("ldy", Mode::Absolute),               /* $ac */
        ins("lda", Mode::Absolute),               /* $ad */
        ins("ldx", Mode::Absolute),               /* $ae */
        ins("lda", Mode::AbsoluteLong),           /* $af */
        ins("bcs", Mode::Relative),               /* $b0 */
        ins("lda", Mode::IndirectIndexed),        /* $b1 */
        ins("lda", Mode::ZeropageIndirect),       /* $b2 */
        ins("lda", Mode::StackRelativeIndirectY), /* $b3 */
        ins("ldy", Mode::ZeropageX),              /* $b4 */
        ins("lda", Mode::ZeropageX),              /* $b5 */
        ins("ldx", Mode::ZeropageY),              /* $b6 */
        ins("lda", Mode::IndirectLongY),          /* $b7 */
        ins("clv", Mode::Implied),                /* $b8 */
        ins("lda", Mode::AbsoluteY),              /* $b9 */
        ins("tsx", Mode::Implied),                /* $ba */
        ins("tyx", Mode::Implied),                /* $bb */
        ins("ldy", Mode::AbsoluteX),              /* $bc */
        ins("lda", Mode::AbsoluteX),              /* $bd */
        ins("ldx", Mode::AbsoluteY),              /* $be */
        ins("lda", Mode::AbsoluteLongX),          /* $bf */
        ins("cpy", Mode::ImmediateX),             /* $c0 */
        ins("cmp", Mode::IndexedIndirect),        /* $c1 */
        ins("rep", Mode::Immediate),              /* $c2 */
        ins("cmp", Mode::StackRelative),          /* $c3 */
        ins("cpy", Mode::Zeropage),               /* $c4 */
        ins("cmp", Mode::Zeropage),               /* $c5 */
        ins("dec", Mode::Zeropage),               /* $c6 */
        ins("cmp", Mode::IndirectLong),           /* $c7 */
        ins("iny", Mode::Implied),                /* $c8 */
        ins("cmp", Mode::ImmediateM),             /* $c9 */
        ins("dex", Mode::Implied),                /* $ca */
        ins("wai", Mode::Implied),                /* $cb */
        ins("cpy", Mode::Absolute),               /* $cc */
        ins("cmp", Mode::Absolute),               /* $cd */
        ins("dec", Mode::Absolute),               /* $ce */
        ins("cmp", Mode::AbsoluteLong),           /* $cf */
        ins("bne", Mode::Relative),               /* $d0 */
        ins("cmp", Mode::IndirectIndexed),        /* $d1 */
        ins("cmp", Mode::ZeropageIndirect),       /* $d2 */
        ins("cmp", Mode::StackRelativeIndirectY), /* $d3 */
        ins("pei", Mode::ZeropageIndirect),       /* $d4 */
        ins("cmp", Mode::ZeropageX),              /* $d5 */
        ins("dec", Mode::ZeropageX),              /* $d6 */
        ins("cmp", Mode::IndirectLongY),          /* $d7 */
        ins("cld", Mode::Implied),                /* $d8 */
        ins("cmp", Mode::AbsoluteY),              /* $d9 */
        ins("phx", Mode::Implied),                /* $da */
        ins("stp", Mode::Implied),                /* $db */
        ins("jml", Mode::AbsoluteIndirectLong),   /* $dc */
        ins("cmp", Mode::AbsoluteX),              /* $dd */
        ins("dec", Mode::AbsoluteX),              /* $de */
        ins("cmp", Mode::AbsoluteLongX),          /* $df */
        ins("cpx", Mode::ImmediateX),             /* $e0 */
        ins("sbc", Mode::IndexedIndirect),        /* $e1 */
        ins("sep", Mode::Immediate),              /* $e2 */
        ins("sbc", Mode::StackRelative),          /* $e3 */
        ins("cpx", Mode::Zeropage),               /* $e4 */
        ins("sbc", Mode::Zeropage),               /* $e5 */
        ins("inc", Mode::Zeropage),               /* $e6 */
        ins("sbc", Mode::IndirectLong),           /* $e7 */
        ins("inx", Mode::Implied),                /* $e8 */
        ins("sbc", Mode::ImmediateM),             /* $e9 */
        ins("nop", Mode::Implied),                /* $ea */
        ins("xba", Mode::Implied),                /* $eb */
        ins("cpx", Mode::Absolute),               /* $ec */
        ins("sbc", Mode::Absolute),               /* $ed */
        ins("inc", Mode::Absolute),               /* $ee */
        ins("sbc", Mode::AbsoluteLong),           /* $ef */
        ins("beq", Mode::Relative),               /* $f0 */
        ins("sbc", Mode::IndirectIndexed),        /* $f1 */
        ins("sbc", Mode::ZeropageIndirect),       /* $f2 */
        ins("sbc", Mode::StackRelativeIndirectY), /* $f3 */
        ins("pea", Mode::Absolute),               /* $f4 */
        ins("sbc", Mode::ZeropageX),              /* $f5 */
        ins("inc", Mode::ZeropageX),              /* $f6 */
        ins("sbc", Mode::IndirectLongY),          /* $f7 */
        ins("sed", Mode::Implied),                /* $f8 */
        ins("sbc", Mode::AbsoluteY),              /* $f9 */
        ins("plx", Mode::Implied),                /* $fa */
        ins("xce", Mode::Implied),                /* $fb */
        ins("jsr", Mode::IndirectX),              /* $fc */
        ins("sbc", Mode::AbsoluteX),              /* $fd */
        ins("inc", Mode::AbsoluteX),              /* $fe */
        ins("sbc", Mode::AbsoluteLongX),          /* $ff */
    ],
];

/// Look up an opcode for a target CPU.
pub fn instruction(opcode: u8, cpu: Cpu) -> Option<Instruction> {
    TABLE[cpu as usize][opcode as usize]
}

/// Canonical opcode for `(mnemonic, mode)` on `cpu`: the slot that carries
/// the same entry on `M6502`, else the lowest slot. When a mnemonic occupies
/// several slots (the undocumented aliases of `M6502X`), the assembler and
/// the disassembler must agree on exactly one of them.
pub fn canonical_opcode(cpu: Cpu, mnemonic: &str, mode: Mode) -> Option<u8> {
    let row = &TABLE[cpu as usize];
    let mut lowest: Option<u8> = None;
    let mut on6502: Option<u8> = None;
    for (op, entry) in row.iter().enumerate() {
        let Some(ins) = entry else {
            continue;
        };
        if ins.mnemonic != mnemonic || ins.mode != mode {
            continue;
        }
        if lowest.is_none() {
            lowest = Some(op as u8);
        }
        if on6502.is_none() && TABLE[0][op] == Some(*ins) {
            on6502 = Some(op as u8);
        }
    }
    on6502.or(lowest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(opcode: u8, cpu: Cpu) -> Option<(&'static str, Mode)> {
        instruction(opcode, cpu).map(|i| (i.mnemonic, i.mode))
    }

    #[test]
    fn table_counts() {
        assert_eq!(TABLE[Cpu::M6502 as usize].iter().flatten().count(), 151);
        assert_eq!(TABLE[Cpu::M65C02 as usize].iter().flatten().count(), 212);
        assert_eq!(TABLE[Cpu::M6502X as usize].iter().flatten().count(), 256);
        assert_eq!(TABLE[Cpu::M65816 as usize].iter().flatten().count(), 256);
    }

    #[test]
    fn the_65816_contains_the_65c02_without_its_bit_instructions() {
        let bit = |m: &str| {
            ["rmb", "smb", "bbr", "bbs"]
                .iter()
                .any(|p| m.starts_with(p))
        };
        let mut replaced = 0;
        for (op, old) in TABLE[Cpu::M65C02 as usize].iter().enumerate() {
            let new = TABLE[Cpu::M65816 as usize][op].unwrap();
            match old {
                Some(old) if bit(old.mnemonic) => replaced += 1,
                // The immediate operands follow the register widths now.
                Some(old) if old.mode == Mode::Immediate => {
                    assert_eq!(new.mnemonic, old.mnemonic, "${op:02x}");
                    assert!(
                        matches!(new.mode, Mode::ImmediateM | Mode::ImmediateX),
                        "${op:02x}"
                    );
                }
                Some(old) => assert_eq!(new, *old, "${op:02x}"),
                None => {}
            }
        }
        assert_eq!(replaced, 32);
    }

    #[test]
    fn wide_set() {
        let w = Cpu::M65816;
        assert_eq!(at(0xA9, w), Some(("lda", Mode::ImmediateM)));
        assert_eq!(at(0xA2, w), Some(("ldx", Mode::ImmediateX)));
        assert_eq!(at(0xC2, w), Some(("rep", Mode::Immediate)));
        assert_eq!(at(0xE2, w), Some(("sep", Mode::Immediate)));
        assert_eq!(at(0x02, w), Some(("cop", Mode::Immediate)));
        assert_eq!(at(0x42, w), Some(("wdm", Mode::Immediate)));
        assert_eq!(at(0xAF, w), Some(("lda", Mode::AbsoluteLong)));
        assert_eq!(at(0xBF, w), Some(("lda", Mode::AbsoluteLongX)));
        assert_eq!(at(0xA7, w), Some(("lda", Mode::IndirectLong)));
        assert_eq!(at(0xB7, w), Some(("lda", Mode::IndirectLongY)));
        assert_eq!(at(0xA3, w), Some(("lda", Mode::StackRelative)));
        assert_eq!(at(0xB3, w), Some(("lda", Mode::StackRelativeIndirectY)));
        assert_eq!(at(0x22, w), Some(("jsl", Mode::AbsoluteLong)));
        assert_eq!(at(0x5C, w), Some(("jml", Mode::AbsoluteLong)));
        assert_eq!(at(0xDC, w), Some(("jml", Mode::AbsoluteIndirectLong)));
        assert_eq!(at(0xFC, w), Some(("jsr", Mode::IndirectX)));
        assert_eq!(at(0x82, w), Some(("brl", Mode::RelativeLong)));
        assert_eq!(at(0x62, w), Some(("per", Mode::RelativeLong)));
        assert_eq!(at(0xF4, w), Some(("pea", Mode::Absolute)));
        assert_eq!(at(0xD4, w), Some(("pei", Mode::ZeropageIndirect)));
        assert_eq!(at(0x54, w), Some(("mvn", Mode::BlockMove)));
        assert_eq!(at(0x44, w), Some(("mvp", Mode::BlockMove)));
        assert_eq!(at(0x6B, w), Some(("rtl", Mode::Implied)));
        assert_eq!(at(0xFB, w), Some(("xce", Mode::Implied)));
        // Every mnemonic and mode has one slot: no opcode needs a rule to
        // be the one the assembler emits.
        for (op, ins) in TABLE[w as usize].iter().enumerate() {
            let ins = ins.unwrap();
            assert_eq!(
                canonical_opcode(w, ins.mnemonic, ins.mode),
                Some(op as u8),
                "${op:02x}"
            );
        }
    }

    #[test]
    fn lengths_follow_the_register_widths() {
        let wide = Widths {
            a16: true,
            x16: false,
        };
        assert_eq!(Mode::ImmediateM.len_at(Widths::default()), 2);
        assert_eq!(Mode::ImmediateM.len_at(wide), 3);
        assert_eq!(Mode::ImmediateX.len_at(wide), 2);
        assert_eq!(Mode::Immediate.len_at(wide), 2);
        assert_eq!(Mode::AbsoluteLong.len_at(wide), 4);
        // REP clears flags (16 bits), SEP sets them (8 bits).
        let w = Widths::default().after(false, 0x30);
        assert_eq!((w.a16, w.x16), (true, true));
        let w = w.after(true, 0x20);
        assert_eq!((w.a16, w.x16), (false, true));
        assert_eq!(w.after(false, 0xCF), w);
    }

    #[test]
    fn operand_sizes() {
        let all = [true, true, true];
        assert_eq!(auto_size(0x12, 0, all), Size::Direct);
        assert_eq!(auto_size(0x100, 0, all), Size::Absolute);
        assert_eq!(auto_size(0xFFFF, 0x01_8000, all), Size::Absolute);
        // A bank byte: absolute in the bank of the code, long elsewhere.
        assert_eq!(auto_size(0x01_8123, 0x01_8000, all), Size::Absolute);
        assert_eq!(auto_size(0x01_0012, 0x01_8000, all), Size::Absolute);
        assert_eq!(auto_size(0x7E_0012, 0x01_8000, all), Size::Long);
        assert_eq!(auto_size(0x01_8123, 0x8000, all), Size::Long);
        // A missing size falls to a larger one, then to a smaller one.
        assert_eq!(auto_size(0x12, 0, [false, true, true]), Size::Absolute);
        assert_eq!(auto_size(0x12, 0, [false, false, true]), Size::Long);
        assert_eq!(auto_size(0x1234, 0, [true, false, false]), Size::Direct);
        assert_eq!(auto_size(0x7E_0012, 0, [true, true, false]), Size::Absolute);
        assert_eq!(auto_size(-1, 0, all), Size::Long);
        assert_eq!(auto_size(-1, 0, [true, true, false]), Size::Absolute);
        assert_eq!(Mode::AbsoluteX.sizes().unwrap().1, Size::Absolute);
        assert_eq!(Mode::ZeropageY.sizes().unwrap().0[2], None);
        assert!(Mode::Indirect.sizes().is_none());
    }

    #[test]
    fn length_matches_mode() {
        for row in TABLE.iter() {
            for ins in row.iter().flatten() {
                assert_eq!(ins.length, ins.mode.len(), "{}", ins.mnemonic);
            }
        }
    }

    #[test]
    fn both_extensions_contain_the_base_set() {
        for (op, base) in TABLE[Cpu::M6502 as usize].iter().enumerate() {
            let Some(base) = base else { continue };
            for cpu in [Cpu::M65C02, Cpu::M6502X] {
                assert_eq!(TABLE[cpu as usize][op], Some(*base), "{cpu} ${op:02x}");
            }
        }
    }

    #[test]
    fn base_set() {
        for cpu in [Cpu::M6502, Cpu::M65C02, Cpu::M6502X] {
            assert_eq!(at(0xBD, cpu), Some(("lda", Mode::AbsoluteX)));
            assert_eq!(at(0xEA, cpu), Some(("nop", Mode::Implied)));
            assert_eq!(at(0x78, cpu), Some(("sei", Mode::Implied)));
            assert_eq!(at(0x20, cpu), Some(("jsr", Mode::Absolute)));
            assert_eq!(at(0x6C, cpu), Some(("jmp", Mode::Indirect)));
            assert_eq!(at(0x96, cpu), Some(("stx", Mode::ZeropageY)));
        }
        // No `STA #`, `STY abs,X` or `STX abs,X` exists on the NMOS 6502.
        for op in [0x02, 0x07, 0x0B, 0x7C, 0x80, 0x89, 0x9C, 0x9E, 0xEB] {
            assert_eq!(at(op, Cpu::M6502), None, "${op:02x}");
        }
    }

    #[test]
    fn cmos_set() {
        let c = Cpu::M65C02;
        assert_eq!(at(0x80, c), Some(("bra", Mode::Relative)));
        assert_eq!(at(0x89, c), Some(("bit", Mode::Immediate)));
        assert_eq!(at(0x9C, c), Some(("stz", Mode::Absolute)));
        assert_eq!(at(0x9E, c), Some(("stz", Mode::AbsoluteX)));
        assert_eq!(at(0x7C, c), Some(("jmp", Mode::IndirectX)));
        assert_eq!(at(0x32, c), Some(("and", Mode::ZeropageIndirect)));
        assert_eq!(at(0x0F, c), Some(("bbr0", Mode::BitBranch)));
        assert_eq!(at(0xFF, c), Some(("bbs7", Mode::BitBranch)));
        assert_eq!(at(0x07, c), Some(("rmb0", Mode::Zeropage)));
        assert_eq!(at(0xF7, c), Some(("smb7", Mode::Zeropage)));
        assert_eq!(at(0xCB, c), Some(("wai", Mode::Implied)));
        assert_eq!(at(0xDB, c), Some(("stp", Mode::Implied)));
        assert_eq!(at(0x0B, c), None);
        assert_eq!(at(0x22, c), None);
    }

    #[test]
    fn undocumented_set() {
        let x = Cpu::M6502X;
        assert_eq!(at(0x07, x), Some(("slo", Mode::Zeropage)));
        assert_eq!(at(0xA7, x), Some(("lax", Mode::Zeropage)));
        assert_eq!(at(0x87, x), Some(("sax", Mode::Zeropage)));
        assert_eq!(at(0xCB, x), Some(("axs", Mode::Immediate)));
        assert_eq!(at(0x9C, x), Some(("shy", Mode::AbsoluteX)));
        assert_eq!(at(0x9E, x), Some(("shx", Mode::AbsoluteY)));
        assert_eq!(at(0x0B, x), Some(("anc", Mode::Immediate)));
        assert_eq!(at(0x80, x), Some(("nop", Mode::Immediate)));
        assert_eq!(at(0xEB, x), Some(("sbc", Mode::Immediate)));
        assert_eq!(at(0x42, x), Some(("jam", Mode::Implied)));
    }

    #[test]
    fn canonical_slots() {
        let x = Cpu::M6502X;
        // The documented slot wins over an undocumented twin...
        assert_eq!(canonical_opcode(x, "nop", Mode::Implied), Some(0xEA));
        assert_eq!(canonical_opcode(x, "sbc", Mode::Immediate), Some(0xE9));
        // ...and among undocumented twins the lowest slot does.
        assert_eq!(canonical_opcode(x, "jam", Mode::Implied), Some(0x02));
        assert_eq!(canonical_opcode(x, "anc", Mode::Immediate), Some(0x0B));
        assert_eq!(canonical_opcode(x, "nop", Mode::Immediate), Some(0x80));
        assert_eq!(canonical_opcode(x, "nop", Mode::Zeropage), Some(0x04));
        assert_eq!(canonical_opcode(x, "nop", Mode::AbsoluteX), Some(0x1C));
        assert_eq!(canonical_opcode(Cpu::M6502, "slo", Mode::Zeropage), None);
    }
}
