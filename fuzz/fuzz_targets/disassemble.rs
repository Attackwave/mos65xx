//! Fuzz the disassembler on arbitrary images, at every CPU level and at
//! any origin: the lines have to cover the image exactly, in order.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

const CPUS: [Cpu; 3] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X];

fuzz_target!(|data: &[u8]| {
    let [selector, lo, hi, image @ ..] = data else {
        return;
    };
    let origin = u16::from_le_bytes([*lo, *hi]);
    let Ok(mut dis) = Disassembler::new(image.to_vec(), origin) else {
        assert!(usize::from(origin) + image.len() > 0x1_0000);
        return;
    };
    dis.set_cpu(CPUS[*selector as usize % CPUS.len()]);

    let lines = dis.disassemble();
    let mut next = u32::from(origin);
    let mut bytes = Vec::with_capacity(image.len());
    for line in &lines {
        assert_eq!(line.address, next, "lines are not contiguous");
        assert!(!line.raw_bytes.is_empty());
        next += line.raw_bytes.len() as u32;
        bytes.extend_from_slice(&line.raw_bytes);
    }
    assert_eq!(bytes, image, "lines do not add up to the image");
});
