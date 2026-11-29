//! Round trip: disassemble an image into source, assemble that source, and
//! require the result to be byte-for-byte the image.

use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

const CPUS: [Cpu; 3] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X];

fn roundtrip(cpu: Cpu, origin: u32, image: &[u8]) {
    let mut dis = Disassembler::new(image.to_vec(), origin);
    dis.set_cpu(cpu);
    let src = dis.source();

    let mut asm = Assembler::new(cpu, 0);
    asm.assemble("roundtrip.s", &src)
        .unwrap_or_else(|_| panic!("{cpu} at ${origin:04x}: {:#?}\n{src}", asm.diags));
    let out = generate_binary(&asm.result.runs).unwrap();
    assert_eq!(out, image, "{cpu} at ${origin:04x}:\n{src}");
}

#[test]
fn opcode_listings() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../mos65xx-asm/tests/goldens");
    for (cpu, name) in [
        (Cpu::M6502, "6502"),
        (Cpu::M6502X, "6502x"),
        (Cpu::M65C02, "65sc02"),
        (Cpu::M65C02, "65c02"),
        (Cpu::M65C02, "w65c02"),
    ] {
        let image = std::fs::read(format!("{dir}/{name}-opcodes.ref")).unwrap();
        roundtrip(cpu, 0, &image);
    }
}

/// Every opcode with operand bytes chosen to hit the boundaries of the
/// assembler's mode selection: zero-page-sized and absolute-sized
/// addresses, and branch displacements in both directions.
#[test]
fn every_opcode_with_boundary_operands() {
    const OPERANDS: [[u8; 2]; 8] = [
        [0x00, 0x00],
        [0x12, 0x00],
        [0xFF, 0x00],
        [0x00, 0x01],
        [0x34, 0x12],
        [0xFF, 0xFF],
        [0x80, 0x80],
        [0x7F, 0x7F],
    ];
    // The image is padded so that branch targets fall on lines, between
    // lines and outside the image, and wrap around the address space at
    // the first and last origin.
    for cpu in CPUS {
        for origin in [0x0000, 0x0200, 0xFFF0] {
            for opcode in 0..=255u8 {
                for [lo, hi] in OPERANDS {
                    roundtrip(cpu, origin, &[0xEA, opcode, lo, hi, 0xEA, 0xEA]);
                }
            }
        }
    }
}

/// Arbitrary bytes, as in the data areas of a real image.
#[test]
fn pseudo_random_images() {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        // xorshift64
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as u8
    };
    for cpu in CPUS {
        for origin in [0x0000, 0x8000, 0xFE00] {
            let image: Vec<u8> = (0..0x200).map(|_| next()).collect();
            roundtrip(cpu, origin, &image);
        }
    }
}

#[test]
fn given_names() {
    let mut dis = Disassembler::new(vec![0xD0, 0x01, 0xF0, 0x7F, 0xEA], 0x800);
    for (addr, name) in [(0x803, "inside"), (0x883, "outside"), (0x804, "last")] {
        dis.add_label(addr, name.to_string());
    }
    let mut asm = Assembler::new(Cpu::M6502, 0);
    asm.assemble("names.s", &dis.source())
        .unwrap_or_else(|_| panic!("{:#?}", asm.diags));
    assert_eq!(
        generate_binary(&asm.result.runs).unwrap(),
        [0xD0, 0x01, 0xF0, 0x7F, 0xEA]
    );
}
