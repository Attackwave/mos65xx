//! Fuzz the round-trip guarantee: the source the disassembler renders for
//! an image, with any set of given names, must assemble back to exactly
//! that image at exactly that address.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

const CPUS: [Cpu; 3] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X];
/// Names chosen to collide with whatever they can: registers, mnemonics,
/// directives without their dot, and the labels the disassembler makes up.
const NAMES: [&str; 8] = ["main", "x", "Y", "nop", "org", "L0000", "Lffff", "b.c_1"];

fuzz_target!(|data: &[u8]| {
    let [selector, lo, hi, labels, rest @ ..] = data else {
        return;
    };
    let origin = u16::from_le_bytes([*lo, *hi]);
    // The first bytes place the names; the rest is the image.
    let count = usize::from(*labels) % (NAMES.len() + 1);
    if rest.len() < 2 * count {
        return;
    }
    let (places, image) = rest.split_at(2 * count);
    let Ok(mut dis) = Disassembler::new(image.to_vec(), origin) else {
        return;
    };
    if image.is_empty() {
        return;
    }
    let cpu = CPUS[*selector as usize % CPUS.len()];
    dis.set_cpu(cpu);
    for (name, place) in NAMES.iter().zip(places.chunks(2)) {
        // An offset from the origin keeps most names in or near the image.
        let addr = origin.wrapping_add(u16::from_le_bytes([place[0], place[1]]) % 0x0140);
        dis.add_label(addr, name).expect("distinct valid names");
    }
    let source = dis.source();

    let mut asm = Assembler::new(cpu, 0x0300);
    asm.file_access = false;
    if asm.assemble("roundtrip.s", &source).is_err() {
        panic!("{cpu}: {:#?}\n{source}", asm.diags);
    }
    let runs = &asm.result.runs;
    assert_eq!(
        generate_binary(runs).expect("image"),
        image,
        "{cpu} at ${origin:04x}:\n{source}"
    );
    let start = runs.iter().map(|r| r.pc).min();
    assert_eq!(start, Some(u32::from(origin)), "{cpu}:\n{source}");
});
