//! CPU instruction-set levels.
//!
//! Each level selects one row of the opcode table in [`crate::opcodes`].
//! `M65C02` and `M6502X` both extend the base `M6502` set, but neither
//! contains the other: they assign different instructions to the opcode
//! slots the NMOS 6502 leaves undocumented. `M65816` extends the 65C02
//! without its bit instructions, whose slots it gives to new addressing
//! modes.

/// The instruction set an assembler or disassembler run targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Cpu {
    /// NMOS 6502 and its repackaged variants (6507, 6510, 8502): the 151
    /// documented opcodes. The variants differ in pins and on-chip I/O,
    /// not in the instruction set.
    #[default]
    M6502 = 0,
    /// CMOS 65C02 as built by WDC (W65C02S): the base set plus `BRA`,
    /// `STZ`, `TSB`/`TRB`, `PHX`/`PHY`/`PLX`/`PLY`, `INC`/`DEC a`, the
    /// `(zp)` forms, `BIT #`/`BIT zp,X`/`BIT abs,X`, `JMP (abs,X)`, the
    /// Rockwell bit instructions `RMBn`/`SMBn`/`BBRn`/`BBSn`, and
    /// `STP`/`WAI`. The 65SC02 lacks the bit instructions and `STP`/`WAI`;
    /// it is handled at this level, which accepts a superset of it.
    M65C02 = 1,
    /// NMOS 6502 plus its undocumented opcodes (`SLO`, `RLA`, `SRE`,
    /// `RRA`, `SAX`, `LAX`, `DCP`, `ISC`, `ANC`, `ALR`, `ARR`, `AXS`,
    /// `LAS`, `TAS`, `SHX`, `SHY`, `SHA`, `ANE`, `JAM` and the `NOP`
    /// variants). Every opcode slot is assigned.
    M6502X = 2,
    /// 65C816 as built by WDC (W65C816S), also the CPU core of the 5A22:
    /// 16-bit accumulator and index registers, a 24-bit address space in
    /// 64K banks, and the long, stack-relative and block-move addressing
    /// modes. Every opcode slot is assigned. The Rockwell bit instructions
    /// of the 65C02 do not exist here.
    M65816 = 3,
}

impl Cpu {
    /// Canonical lowercase name (`"6502"`, `"65c02"`, `"6502x"`,
    /// `"65816"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Cpu::M6502 => "6502",
            Cpu::M65C02 => "65c02",
            Cpu::M6502X => "6502x",
            Cpu::M65816 => "65816",
        }
    }

    /// The highest address of the CPU: `$FFFF`, or `$FFFFFF` with a bank
    /// byte on the 65816.
    pub fn max_address(self) -> u32 {
        match self {
            Cpu::M65816 => 0xFF_FFFF,
            _ => 0xFFFF,
        }
    }

    /// Parse a name, case-insensitively.
    ///
    /// Accepted: `6502`/`mos6502`/`6507`/`6510`/`8502` -> [`Cpu::M6502`];
    /// `65c02`/`w65c02`/`65sc02` -> [`Cpu::M65C02`]; `6502x` ->
    /// [`Cpu::M6502X`]; `65816`/`65c816`/`w65c816` -> [`Cpu::M65816`].
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "6502" | "mos6502" | "6507" | "6510" | "8502" => Some(Cpu::M6502),
            "65c02" | "w65c02" | "65sc02" => Some(Cpu::M65C02),
            "6502x" => Some(Cpu::M6502X),
            "65816" | "65c816" | "w65c816" => Some(Cpu::M65816),
            _ => None,
        }
    }
}

impl std::fmt::Display for Cpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_roundtrip() {
        for (s, cpu) in [
            ("6502", Cpu::M6502),
            ("MOS6502", Cpu::M6502),
            ("6507", Cpu::M6502),
            ("6510", Cpu::M6502),
            ("8502", Cpu::M6502),
            ("65C02", Cpu::M65C02),
            ("W65C02", Cpu::M65C02),
            ("65sc02", Cpu::M65C02),
            ("6502X", Cpu::M6502X),
            ("65816", Cpu::M65816),
            ("65C816", Cpu::M65816),
            ("w65c816", Cpu::M65816),
        ] {
            assert_eq!(Cpu::parse(s), Some(cpu), "parse({s:?})");
            assert_eq!(Cpu::parse(cpu.as_str()), Some(cpu));
        }
        assert_eq!(Cpu::parse("8080"), None);
        assert_eq!(Cpu::parse(""), None);
        assert_eq!(Cpu::default(), Cpu::M6502);
        assert_eq!(Cpu::M65C02.max_address(), 0xFFFF);
        assert_eq!(Cpu::M65816.max_address(), 0xFF_FFFF);
    }
}
