//! Single-instruction decoder for the 65xx family.
//!
//! The core primitive is [`decode`]: given the image bytes and an offset
//! into them, it looks up the opcode in the table for a CPU level and
//! consumes the operand bytes the mode requires. Opcodes the level does not
//! define (and instructions truncated by the end of the image) return
//! `None`, so callers emit data bytes instead.
//!
//! On the 65816 the length of an immediate operand depends on the width of
//! the register it is for, so the caller states the widths in effect.

use mos65xx_core::cpu::Cpu;
use mos65xx_core::opcodes::{Mode, Widths, instruction};

/// One decoded 65xx instruction. Values come from [`decode`] only, which
/// keeps `bytes` and `target` consistent with `mode`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Decoded {
    /// Address the instruction was read from.
    pub addr: u32,
    pub opcode: u8,
    /// Full instruction bytes, opcode first.
    pub bytes: Vec<u8>,
    pub mnemonic: &'static str,
    pub mode: Mode,
    /// Branch displacement target, for the `Relative`, `RelativeLong` and
    /// `BitBranch` modes.
    pub target: Option<u32>,
}

/// Decode one instruction starting at byte offset `off` of `bytes`.
///
/// `addr` is the address that offset maps to (image base plus `off`); it is
/// only used to compute the branch target. `widths` are the register
/// widths in effect, which matter on the 65816 only. Returns `None` when
/// the opcode is not defined at `cpu` or the instruction's bytes run past
/// the end of the image.
pub fn decode(bytes: &[u8], off: usize, addr: u32, cpu: Cpu, widths: Widths) -> Option<Decoded> {
    let opcode = *bytes.get(off)?;
    let ins = instruction(opcode, cpu)?;
    let end = off.checked_add(usize::from(ins.mode.len_at(widths)))?;
    let full = bytes.get(off..end)?;
    Some(Decoded {
        addr,
        opcode,
        bytes: full.to_vec(),
        mnemonic: ins.mnemonic,
        mode: ins.mode,
        target: branch_target(addr, ins.mode, full),
    })
}

fn branch_target(addr: u32, mode: Mode, full: &[u8]) -> Option<u32> {
    // The displacement is measured from the end of the instruction and
    // sign-extended to the 16 bits of the program counter.
    let displacement = match mode {
        Mode::Relative => full[1] as i8 as u16,
        Mode::BitBranch => full[2] as i8 as u16,
        Mode::RelativeLong => u16::from_le_bytes([full[1], full[2]]),
        _ => return None,
    };
    // The program counter wraps within its bank; the bank byte stays.
    let low = (addr as u16)
        .wrapping_add(full.len() as u16)
        .wrapping_add(displacement);
    Some(addr & !0xFFFF | u32::from(low))
}

/// Format the operand of a decoded instruction as the assembler reads it.
///
/// `resolve` turns a branch target address into the name to print — a label
/// when the disassembler found one, a hex address otherwise. Returns `None`
/// for implied mode (the mnemonic stands alone).
pub fn format_operand(d: &Decoded, resolve: impl Fn(u32) -> String) -> Option<String> {
    let b = &d.bytes[1..];
    let zp = |v: u8| format!("${v:02x}");
    let abs = || format!("${:04x}", u16::from_le_bytes([b[0], b[1]]));
    let long = || format!("${:02x}{:02x}{:02x}", b[2], b[1], b[0]);
    Some(match d.mode {
        Mode::Implied => return None,
        Mode::Accumulator => "a".to_string(),
        // One byte, or two for a 16-bit register.
        // The signature byte of `COP` and `WDM` is written bare, which both
        // this assembler and others read.
        Mode::Immediate if matches!(d.mnemonic, "cop" | "wdm") => zp(b[0]),
        Mode::Immediate | Mode::ImmediateM | Mode::ImmediateX => match b {
            [low, high] => format!("#${high:02x}{low:02x}"),
            _ => format!("#{}", zp(b[0])),
        },
        Mode::Zeropage => zp(b[0]),
        Mode::ZeropageX => format!("{},x", zp(b[0])),
        Mode::ZeropageY => format!("{},y", zp(b[0])),
        Mode::Absolute => abs(),
        Mode::AbsoluteX => format!("{},x", abs()),
        Mode::AbsoluteY => format!("{},y", abs()),
        Mode::AbsoluteLong => long(),
        Mode::AbsoluteLongX => format!("{},x", long()),
        Mode::IndexedIndirect => format!("({},x)", zp(b[0])),
        Mode::IndirectIndexed => format!("({}),y", zp(b[0])),
        Mode::ZeropageIndirect => format!("({})", zp(b[0])),
        Mode::IndirectLong => format!("[{}]", zp(b[0])),
        Mode::IndirectLongY => format!("[{}],y", zp(b[0])),
        Mode::Indirect => format!("({})", abs()),
        Mode::IndirectX => format!("({},x)", abs()),
        Mode::AbsoluteIndirectLong => format!("[{}]", abs()),
        Mode::StackRelative => format!("{},s", zp(b[0])),
        Mode::StackRelativeIndirectY => format!("({},s),y", zp(b[0])),
        // Source bank first; it is the second operand byte. `#` marks a
        // bank byte: without it the operand would be an address.
        Mode::BlockMove => format!("#{},#{}", zp(b[1]), zp(b[0])),
        Mode::BitBranch => {
            let t = d.target.expect("bit branch without target");
            format!("{}, {}", zp(b[0]), resolve(t))
        }
        Mode::Relative | Mode::RelativeLong => {
            let t = d.target.expect("relative branch without target");
            resolve(t)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_known_and_unknown() {
        let bytes = [0xA9, 0x12, 0x22, 0xA9];
        let d = decode(&bytes, 0, 0x800, Cpu::M6502, Widths::default()).unwrap();
        assert_eq!(d.mnemonic, "lda");
        assert_eq!(d.bytes, vec![0xA9, 0x12]);
        assert_eq!(
            format_operand(&d, |t| format!("${t:04x}")),
            Some("#$12".into())
        );
        // 0x22 (JAM) is not defined on the documented 6502.
        assert!(decode(&bytes, 2, 0x802, Cpu::M6502, Widths::default()).is_none());
        assert!(decode(&bytes, 2, 0x802, Cpu::M6502X, Widths::default()).is_some());
        // Truncated operand: the last byte has no room for its operand.
        assert!(decode(&bytes, 3, 0x803, Cpu::M6502, Widths::default()).is_none());
    }

    #[test]
    fn operand_forms() {
        // LDA $12,X; LDA ($34,y); BNE +2; BBR0 $10,-1
        let bytes = [0xB5, 0x12, 0x11, 0x34, 0xD0, 0x02, 0x0F, 0x10, 0xFF];
        let res = |t: u32| format!("L{t:04x}");
        let d = decode(&bytes, 0, 0, Cpu::M65C02, Widths::default()).unwrap();
        assert_eq!(format_operand(&d, res), Some("$12,x".into()));
        let d = decode(&bytes, 2, 2, Cpu::M65C02, Widths::default()).unwrap();
        assert_eq!(format_operand(&d, res), Some("($34),y".into()));
        let d = decode(&bytes, 4, 4, Cpu::M6502, Widths::default()).unwrap();
        assert_eq!(format_operand(&d, res), Some("L0008".into()));
        let d = decode(&bytes, 6, 6, Cpu::M65C02, Widths::default()).unwrap();
        assert_eq!(format_operand(&d, res), Some("$10, L0008".into()));
    }

    #[test]
    fn wide_forms() {
        let w = Cpu::M65816;
        let narrow = Widths::default();
        let wide = Widths {
            a16: true,
            x16: false,
        };
        let text = |bytes: &[u8], addr: u32, widths: Widths| {
            let d = decode(bytes, 0, addr, w, widths).unwrap();
            assert_eq!(d.bytes, bytes, "{bytes:02x?}");
            format_operand(&d, |t| format!("${t:06x}")).unwrap()
        };
        // An immediate operand is as wide as its register.
        assert_eq!(text(&[0xA9, 0x34], 0, narrow), "#$34");
        assert_eq!(text(&[0xA9, 0x34, 0x12], 0, wide), "#$1234");
        assert_eq!(text(&[0xA2, 0x34], 0, wide), "#$34");
        assert_eq!(text(&[0xC2, 0x30], 0, wide), "#$30");
        assert!(decode(&[0xA9, 0x34], 0, 0, w, wide).is_none());
        assert_eq!(text(&[0xAF, 0x56, 0x34, 0x12], 0, narrow), "$123456");
        assert_eq!(text(&[0xBF, 0x56, 0x34, 0x12], 0, narrow), "$123456,x");
        assert_eq!(text(&[0xA7, 0x12], 0, narrow), "[$12]");
        assert_eq!(text(&[0xB7, 0x12], 0, narrow), "[$12],y");
        assert_eq!(text(&[0xDC, 0x34, 0x12], 0, narrow), "[$1234]");
        assert_eq!(text(&[0xA3, 0x12], 0, narrow), "$12,s");
        assert_eq!(text(&[0xB3, 0x12], 0, narrow), "($12,s),y");
        assert_eq!(text(&[0x54, 0x7F, 0x7E], 0, narrow), "#$7e,#$7f");
        assert_eq!(text(&[0x02, 0x12], 0, narrow), "$12");
        // Branches stay in the bank of the instruction and wrap there.
        assert_eq!(text(&[0xD0, 0x02], 0x01_8000, narrow), "$018004");
        assert_eq!(text(&[0x80, 0xFD], 0x01_0000, narrow), "$01ffff");
        assert_eq!(text(&[0x82, 0x00, 0x80], 0x01_8000, narrow), "$010003");
        assert_eq!(text(&[0x62, 0xFD, 0xFF], 0x01_FFFE, narrow), "$01fffe");
    }

    #[test]
    fn accumulator_and_implied() {
        let d = decode(&[0x0A], 0, 0, Cpu::M6502, Widths::default()).unwrap();
        assert_eq!(format_operand(&d, |_| String::new()), Some("a".into()));
        let d = decode(&[0xEA], 0, 0, Cpu::M6502, Widths::default()).unwrap();
        assert_eq!(format_operand(&d, |_| String::new()), None);
    }
}
