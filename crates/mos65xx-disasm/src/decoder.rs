//! Single-instruction decoder for the 65xx family.
//!
//! The core primitive is [`decode`]: given the image bytes and an offset
//! into them, it looks up the opcode in the table for a CPU level and
//! consumes the operand bytes the mode requires. Opcodes the level does not
//! define (and instructions truncated by the end of the image) return
//! `None`, so callers emit data bytes instead.

use mos65xx_core::cpu::Cpu;
use mos65xx_core::opcodes::{Mode, instruction};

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
    /// Branch displacement target, for `Relative` and `BitBranch` modes.
    pub target: Option<u32>,
}

/// Decode one instruction starting at byte offset `off` of `bytes`.
///
/// `addr` is the address that offset maps to (image base plus `off`); it is
/// only used to compute the branch target. Returns `None` when the opcode is
/// not defined at `cpu` or the instruction's bytes run past the end of the
/// image.
pub fn decode(bytes: &[u8], off: usize, addr: u32, cpu: Cpu) -> Option<Decoded> {
    let opcode = *bytes.get(off)?;
    let ins = instruction(opcode, cpu)?;
    let end = off.checked_add(ins.length as usize)?;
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
    match mode {
        // Displacement is measured from the end of the instruction; the
        // `as i8` round-trip keeps two's-complement negatives negative and
        // the final `as u16` wraps the sum into the 16-bit address space.
        Mode::Relative => {
            Some((addr.wrapping_add(2).wrapping_add((full[1] as i8) as u32)) as u16 as u32)
        }
        Mode::BitBranch => {
            Some((addr.wrapping_add(3).wrapping_add((full[2] as i8) as u32)) as u16 as u32)
        }
        _ => None,
    }
}

/// Format the operand of a decoded instruction as the assembler reads it.
///
/// `resolve` turns a branch target address into the name to print — a label
/// when the disassembler found one, a hex address otherwise. Returns `None`
/// for implied mode (the mnemonic stands alone).
pub fn format_operand(d: &Decoded, resolve: impl Fn(u32) -> String) -> Option<String> {
    let b = &d.bytes[1..];
    let zp = |v: u8| format!("${v:02x}");
    let abs = |v: u16| format!("${v:04x}");
    Some(match d.mode {
        Mode::Implied => return None,
        Mode::Accumulator => "a".to_string(),
        Mode::Immediate => format!("#{}", zp(b[0])),
        Mode::Zeropage => zp(b[0]),
        Mode::ZeropageX => format!("{},x", zp(b[0])),
        Mode::ZeropageY => format!("{},y", zp(b[0])),
        Mode::Absolute => abs(u16::from_le_bytes([b[0], b[1]])),
        Mode::AbsoluteX => format!("{},x", abs(u16::from_le_bytes([b[0], b[1]]))),
        Mode::AbsoluteY => format!("{},y", abs(u16::from_le_bytes([b[0], b[1]]))),
        Mode::IndexedIndirect => format!("({},x)", zp(b[0])),
        Mode::IndirectIndexed => format!("({}),y", zp(b[0])),
        Mode::ZeropageIndirect => format!("({})", zp(b[0])),
        Mode::Indirect => format!("({})", abs(u16::from_le_bytes([b[0], b[1]]))),
        Mode::IndirectX => format!("({},x)", abs(u16::from_le_bytes([b[0], b[1]]))),
        Mode::BitBranch => {
            let t = d.target.expect("bit branch without target");
            format!("{}, {}", zp(b[0]), resolve(t))
        }
        Mode::Relative => {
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
        let d = decode(&bytes, 0, 0x800, Cpu::M6502).unwrap();
        assert_eq!(d.mnemonic, "lda");
        assert_eq!(d.bytes, vec![0xA9, 0x12]);
        assert_eq!(
            format_operand(&d, |t| format!("${t:04x}")),
            Some("#$12".into())
        );
        // 0x22 (JAM) is not defined on the documented 6502.
        assert!(decode(&bytes, 2, 0x802, Cpu::M6502).is_none());
        assert!(decode(&bytes, 2, 0x802, Cpu::M6502X).is_some());
        // Truncated operand: the last byte has no room for its operand.
        assert!(decode(&bytes, 3, 0x803, Cpu::M6502).is_none());
    }

    #[test]
    fn operand_forms() {
        // LDA $12,X; LDA ($34,y); BNE +2; BBR0 $10,-1
        let bytes = [0xB5, 0x12, 0x11, 0x34, 0xD0, 0x02, 0x0F, 0x10, 0xFF];
        let res = |t: u32| format!("L{t:04x}");
        let d = decode(&bytes, 0, 0, Cpu::M65C02).unwrap();
        assert_eq!(format_operand(&d, res), Some("$12,x".into()));
        let d = decode(&bytes, 2, 2, Cpu::M65C02).unwrap();
        assert_eq!(format_operand(&d, res), Some("($34),y".into()));
        let d = decode(&bytes, 4, 4, Cpu::M6502).unwrap();
        assert_eq!(format_operand(&d, res), Some("L0008".into()));
        let d = decode(&bytes, 6, 6, Cpu::M65C02).unwrap();
        assert_eq!(format_operand(&d, res), Some("$10, L0008".into()));
    }

    #[test]
    fn accumulator_and_implied() {
        let d = decode(&[0x0A], 0, 0, Cpu::M6502).unwrap();
        assert_eq!(format_operand(&d, |_| String::new()), Some("a".into()));
        let d = decode(&[0xEA], 0, 0, Cpu::M6502).unwrap();
        assert_eq!(format_operand(&d, |_| String::new()), None);
    }
}
