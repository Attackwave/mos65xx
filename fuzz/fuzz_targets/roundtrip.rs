//! Fuzz the round-trip guarantee: the source the disassembler renders for
//! an image must assemble back to exactly that image.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

const CPUS: [Cpu; 3] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X];

fuzz_target!(|data: &[u8]| {
    let [selector, page, image @ ..] = data else {
        return;
    };
    // The guarantee covers images that fit the address space.
    let origin = u32::from(*page) << 8;
    if image.is_empty() || origin as usize + image.len() > 0x10000 {
        return;
    }
    let cpu = CPUS[*selector as usize % CPUS.len()];
    let mut dis = Disassembler::new(image.to_vec(), origin);
    dis.set_cpu(cpu);
    let source = dis.source();

    let mut asm = Assembler::new(cpu, 0);
    if asm.assemble("roundtrip.s", &source).is_err() {
        panic!("{cpu}: {:#?}\n{source}", asm.diags);
    }
    let out = generate_binary(&asm.result.runs).expect("image");
    assert_eq!(out, image, "{cpu} at ${origin:04x}:\n{source}");
});
