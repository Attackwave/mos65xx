//! Two-pass MOS 65xx assembler.
//!
//! The entry point is [`assembler::Assembler`]: construct one with a target
//! CPU level and an origin address, call [`assembler::Assembler::assemble`]
//! with the source text, then read back [`assembler::Assembled::runs`]
//! (per-statement PC + bytes), [`assembler::Assembled::symbols`] (labels
//! plus equates) and the counts. Diagnostics land in
//! [`assembler::Assembler::diags`].
//!
//! ```
//! use mos65xx_asm::assembler::Assembler;
//! use mos65xx_asm::output::generate_binary;
//! use mos65xx_core::Cpu;
//!
//! let mut asm = Assembler::new(Cpu::M6502, 0x0000);
//! asm.assemble("test.s", "
//! start:
//!     lda #$12
//!     sta $10
//!     jmp start
//! ").unwrap();
//!
//! assert_eq!(asm.result.symbols["start"], 0);
//! let image = generate_binary(&asm.result.runs).unwrap();
//! assert_eq!(image, vec![0xA9, 0x12, 0x85, 0x10, 0x4C, 0x00, 0x00]);
//! ```
//!
//! # Module map
//!
//! - [`assembler`] — the two-pass driver (`Assembler`, `Run`, `Assembled`).
//! - `directives` (internal) — preprocessing: includes, conditionals,
//!   macros, `.rept`, equates, and the parse of each line into a statement.
//! - [`encoder`] — `(mnemonic, operands)` → mode + canonical opcode + bytes.
//! - [`expr`] — the expression parser used for every numeric field.
//! - [`output`] — flat binary, Motorola S-Record, and Intel Hex writers.

pub mod assembler;
mod directives;

pub use directives::{
    MAX_BLOCK_DEPTH, MAX_ERRORS, MAX_EXPANDED_BYTES, MAX_EXPANDED_LINES, MAX_INCLUDE_DEPTH,
    MAX_MACRO_DEPTH, MAX_WARNINGS, decode_source,
};
pub mod encoder;
pub mod expr;
pub mod output;
