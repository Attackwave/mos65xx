//! Fuzz the round-trip guarantee: the source the disassembler renders for
//! an image, with any set of given names, must assemble back to exactly
//! that image at exactly that address.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_core::opcodes::Widths;
use mos65xx_disasm::disassembler::Disassembler;

const CPUS: [Cpu; 4] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X, Cpu::M65816];
/// The banks an image is placed in on the 65816.
const BANKS: [u32; 4] = [0x00_0000, 0x01_0000, 0x7E_0000, 0xFF_0000];
/// Names chosen to collide with whatever they can: registers, mnemonics,
/// directives without their dot, and the labels the disassembler makes up.
const NAMES: [&str; 8] = ["main", "x", "Y", "nop", "org", "L0000", "Lffff", "b.c_1"];

fuzz_target!(|data: &[u8]| {
    let [selector, lo, hi, labels, rest @ ..] = data else {
        return;
    };
    let cpu = CPUS[*selector as usize % CPUS.len()];
    // The selector also picks the bank, where the level has banks.
    let bank = match cpu {
        Cpu::M65816 => BANKS[(*selector as usize / CPUS.len()) % BANKS.len()],
        _ => 0,
    };
    let low = u16::from_le_bytes([*lo, *hi]);
    let origin = bank | u32::from(low);
    // The first bytes place the names; the rest is the image.
    let count = usize::from(*labels) % (NAMES.len() + 1);
    if rest.len() < 2 * count {
        return;
    }
    let (places, image) = rest.split_at(2 * count);
    let Ok(mut dis) = Disassembler::new(image.to_vec(), origin, cpu) else {
        return;
    };
    if image.is_empty() {
        return;
    }
    for (name, place) in NAMES.iter().zip(places.chunks(2)) {
        // An offset from the origin keeps most names in or near the image;
        // every sixteenth one goes to bank zero.
        let place = u16::from_le_bytes([place[0], place[1]]);
        let near = u32::from(low.wrapping_add(place % 0x0140));
        let addr = if place >> 12 == 0 { near } else { bank | near };
        dis.add_label(addr, name).expect("distinct valid names");
    }
    if selector & 0x80 != 0 {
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
    assert_eq!(start, Some(origin), "{cpu}:\n{source}");
});
