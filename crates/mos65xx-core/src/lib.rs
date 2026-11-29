//! Shared types, errors and the 65xx opcode table.
//!
//! This crate is the common foundation for the `mos65xx-asm` and
//! `mos65xx-disasm` crates. It contains no assembler or disassembler logic
//! of its own: the [`opcodes::Instruction`] table in [`opcodes`] is the single source
//! of truth for opcodes, addressing modes and instruction lengths across all
//! 65xx variants, and the error types plus line/token helpers are shared
//! utilities.
//!
//! Every 65xx instruction is one opcode byte followed by zero to two
//! operand bytes, so the opcode table is a flat 256-slot array per CPU
//! level.
//!
//! ```
//! use mos65xx_core::Cpu;
//! use mos65xx_core::opcodes::{instruction, Mode};
//!
//! // LDA absolute X-indexed: opcode 0xBD
//! let ins = instruction(0xBD, Cpu::M6502).unwrap();
//! assert_eq!(ins.mnemonic, "lda");
//! assert_eq!(ins.mode, Mode::AbsoluteX);
//! assert_eq!(ins.length, 3);
//!
//! // 0x22 is undocumented: only the 6502X level decodes it
//! assert!(instruction(0x22, Cpu::M6502).is_none());
//! assert_eq!(instruction(0x22, Cpu::M6502X).unwrap().mnemonic, "jam");
//! ```

pub mod cpu;
pub mod errors;
pub mod opcodes;
pub mod operands;
pub mod tokens;
pub mod utils;

pub use cpu::Cpu;
pub use errors::{Diagnostic, Severity};
