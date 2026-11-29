//! Fuzz the disassembler on arbitrary images, at every CPU level and at
//! origins that put the image at either end of the address space.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

const CPUS: [Cpu; 3] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X];
const ORIGINS: [u32; 4] = [0x0000, 0x0800, 0xFF00, 0xFFFF];

fuzz_target!(|data: &[u8]| {
    let Some((&selector, image)) = data.split_first() else {
        return;
    };
    let mut dis = Disassembler::new(image.to_vec(), ORIGINS[selector as usize / 4 % 4]);
    dis.set_cpu(CPUS[selector as usize % CPUS.len()]);
    dis.add_label(0x0802, "given".to_string());
    let _ = dis.disassemble();
    let _ = dis.source();
});
