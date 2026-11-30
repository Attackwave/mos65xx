//! Fuzz the disassembler on arbitrary images, at every CPU level and at
//! any origin: the lines have to cover the image exactly, in order.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_core::Cpu;
use mos65xx_core::opcodes::Widths;
use mos65xx_disasm::disassembler::Disassembler;

const CPUS: [Cpu; 4] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X, Cpu::M65816];
/// The banks an image is placed in on the 65816.
const BANKS: [u32; 4] = [0x00_0000, 0x01_0000, 0x7E_0000, 0xFF_0000];

fuzz_target!(|data: &[u8]| {
    let [selector, lo, hi, image @ ..] = data else {
        return;
    };
    let cpu = CPUS[*selector as usize % CPUS.len()];
    let bank = match cpu {
        Cpu::M65816 => BANKS[(*selector as usize / CPUS.len()) % BANKS.len()],
        _ => 0,
    };
    let low = u16::from_le_bytes([*lo, *hi]);
    let origin = bank | u32::from(low);
    let Ok(mut dis) = Disassembler::new(image.to_vec(), origin, cpu) else {
        assert!(usize::from(low) + image.len() > 0x1_0000);
        return;
    };

    if !image.is_empty() && selector & 0x80 != 0 {
        // Tracing from the origin and the vectors, with widths from the
        // selector, and with the tables it finds.
        let widths = Widths {
            a16: selector & 0x20 != 0,
            x16: selector & 0x40 != 0,
        };
        dis.add_entry(origin, widths)
            .expect("the origin lies in the image");
        dis.trace_vectors();
        if selector & 0x10 != 0 {
            dis.find_tables();
        }
    }
    let lines = dis.disassemble();
    let mut next = origin;
    let mut bytes = Vec::with_capacity(image.len());
    for line in &lines {
        assert_eq!(line.address, next, "lines are not contiguous");
        assert!(!line.raw_bytes.is_empty());
        next += line.raw_bytes.len() as u32;
        bytes.extend_from_slice(&line.raw_bytes);
    }
    assert_eq!(bytes, image, "lines do not add up to the image");
});
