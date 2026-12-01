//! MOS 65xx instruction decoder and disassembler.
//!
//! The core primitive is [`decoder::decode`]: one instruction at a time
//! against the opcode table of a CPU level, so an opcode the level does not
//! define simply falls out as data. [`disassembler::Disassembler`] wraps it
//! in a two-pass walk, linear or along the control flow: pass 1 discovers
//! branch targets, pass 2 emits the lines with those targets named.
//!
//! ```
//! use mos65xx_core::Cpu;
//! use mos65xx_core::opcodes::Widths;
//! use mos65xx_disasm::decoder::{decode, format_operand};
//!
//! // LDA #$12
//! let d = decode(&[0xA9, 0x12], 0, 0x800, Cpu::M6502, Widths::default()).unwrap();
//! assert_eq!(d.mnemonic, "lda");
//! assert_eq!(format_operand(&d, |t| format!("${t:04x}")), Some("#$12".into()));
//! ```

pub mod decoder;
pub mod disassembler;
pub mod nes;
pub mod rom;
