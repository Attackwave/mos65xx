//! Golden tests: assemble each `tests/goldens/*.s` opcode listing and
//! compare the image byte for byte against the matching `.ref`.
//!
//! All but the 65816 listing are unmodified third-party files (see
//! `tests/goldens/README.md`). Each selects its CPU level with a leading
//! `.setcpu`, so every test starts from the default level.

use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;

fn check(name: &str) {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/goldens");
    let src = std::fs::read_to_string(format!("{dir}/{name}-opcodes.s")).unwrap();
    let want = std::fs::read(format!("{dir}/{name}-opcodes.ref")).unwrap();

    let mut asm = Assembler::new(Cpu::M6502, 0);
    asm.assemble(name, &src)
        .unwrap_or_else(|_| panic!("assembly failed: {:#?}", asm.diags));
    assert_eq!(generate_binary(&asm.result.runs).unwrap(), want);
}

#[test]
fn golden_6502() {
    check("6502");
}

#[test]
fn golden_6502x() {
    check("6502x");
}

#[test]
fn golden_65sc02() {
    check("65sc02");
}

#[test]
fn golden_65c02() {
    check("65c02");
}

#[test]
fn golden_w65c02() {
    check("w65c02");
}

#[test]
fn golden_65816() {
    check("65816");
}
