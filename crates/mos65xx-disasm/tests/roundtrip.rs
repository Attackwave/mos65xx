//! Round trip: disassemble an image into source, assemble that source, and
//! require the result to be byte-for-byte the image, at the same address.

use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_core::opcodes::Widths;
use mos65xx_disasm::disassembler::Disassembler;
use mos65xx_disasm::rom::{Mapping, Rom};

const CPUS: [Cpu; 4] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X, Cpu::M65816];

/// Assemble what `dis` renders and compare it with `image` at `origin`.
fn check(dis: &Disassembler, cpu: Cpu, origin: u32, image: &[u8]) {
    let src = dis.source();
    // The origin of the assembler is deliberately a different one: the
    // source has to place itself.
    let mut asm = Assembler::new(cpu, 0x0300);
    asm.assemble("roundtrip.s", &src)
        .unwrap_or_else(|_| panic!("{cpu} at ${origin:04x}: {:#?}\n{src}", asm.diags));
    let runs = &asm.result.runs;
    assert_eq!(
        generate_binary(runs).unwrap(),
        image,
        "{cpu} at ${origin:04x}:\n{src}"
    );
    let start = runs.iter().map(|r| r.pc).min();
    assert_eq!(start, Some(origin), "{cpu}:\n{src}");
}

fn roundtrip(cpu: Cpu, origin: u32, image: &[u8]) {
    let dis = Disassembler::new(image.to_vec(), origin, cpu).unwrap();
    check(&dis, cpu, origin, image);
}

/// The banks an image is tried in: the only one there is, or on the 65816
/// the first, one in the middle and the last.
fn banks(cpu: Cpu) -> &'static [u32] {
    match cpu {
        Cpu::M65816 => &[0x00_0000, 0x01_0000, 0xFF_0000],
        _ => &[0],
    }
}

/// A small deterministic generator (xorshift64).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 16
    }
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
        (Cpu::M65816, "65816"),
    ] {
        let image = std::fs::read(format!("{dir}/{name}-opcodes.ref")).unwrap();
        roundtrip(cpu, 0, &image);
    }
}

/// Every opcode with operand bytes chosen to hit the boundaries of the
/// assembler's mode selection: zero-page-sized, absolute-sized and long
/// addresses, in the bank of the image and in another one, and branch
/// displacements in both directions. On the 65816 each is tried with
/// every combination of register widths.
#[test]
fn every_opcode_with_boundary_operands() {
    const OPERANDS: [[u8; 3]; 12] = [
        [0x00, 0x00, 0x00],
        [0x12, 0x00, 0x00],
        [0xFF, 0x00, 0x00],
        [0x00, 0x01, 0x00],
        [0x34, 0x12, 0x00],
        [0xFF, 0xFF, 0x00],
        [0x80, 0x80, 0x00],
        [0x7F, 0x7F, 0x00],
        [0x12, 0x00, 0x01],
        [0x34, 0x12, 0x01],
        [0x34, 0x12, 0x7E],
        [0xFF, 0xFF, 0xFF],
    ];
    // `REP` instructions that leave each combination of register widths.
    const WIDTHS: [&[u8]; 4] = [&[], &[0xC2, 0x20], &[0xC2, 0x10], &[0xC2, 0x30]];
    // The image is padded so that branch targets fall on lines, between
    // lines and outside the image, and wrap around the bank at its first
    // and last origin.
    for cpu in CPUS {
        let widths = if cpu == Cpu::M65816 {
            &WIDTHS[..]
        } else {
            &WIDTHS[..1]
        };
        for (bank, prefix) in banks(cpu)
            .iter()
            .flat_map(|b| widths.iter().map(move |w| (b, w)))
        {
            for opcode in 0..=255u8 {
                for [lo, hi, far] in OPERANDS {
                    let mut image = prefix.to_vec();
                    image.extend_from_slice(&[0xEA, opcode, lo, hi, far, 0xEA, 0xEA]);
                    let last = 0x1_0000 - image.len() as u32;
                    for origin in [0x0000, 0x0200, last] {
                        roundtrip(cpu, bank | origin, &image);
                    }
                }
            }
        }
    }
}

/// Arbitrary bytes, as in the data areas of a real image.
#[test]
fn pseudo_random_images() {
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    for cpu in CPUS {
        for bank in banks(cpu) {
            for origin in [0x0000, 0x8001, 0xFE00] {
                let image: Vec<u8> = (0..0x200).map(|_| random.next() as u8).collect();
                roundtrip(cpu, bank | origin, &image);
            }
        }
    }
}

/// Given names anywhere: on lines, inside instructions, outside the
/// image, and spelled like generated labels, mnemonics or registers.
#[test]
fn pseudo_random_images_with_given_names() {
    const NAMES: [&str; 8] = ["main", "x", "Y", "nop", "L0004", "byte", "loop.1", "_z"];
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    for round in 0..800 {
        let cpu = CPUS[round % CPUS.len()];
        let len = 1 + (random.next() % 48) as usize;
        let bank = banks(cpu)[(random.next() % 3) as usize % banks(cpu).len()];
        let origin = bank
            | match round % 5 {
                0 => 0,
                1 => (0x1_0000 - len) as u32,
                _ => (random.next() % (0x1_0000 - len as u64)) as u32,
            };
        let image: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
        let mut dis = Disassembler::new(image.clone(), origin, cpu).unwrap();
        for name in NAMES.iter().take((random.next() % 9) as usize) {
            // Mostly near the image, so that branches hit the names.
            let near = origin + (random.next() % (len as u64 + 8)) as u32;
            let addr = if random.next().is_multiple_of(4) {
                random.next() as u32
            } else {
                near
            };
            dis.add_label(addr & cpu.max_address(), name).unwrap();
        }
        check(&dis, cpu, origin, &image);
    }
}

/// Tracing from arbitrary entries with arbitrary widths, with data marked
/// anywhere: every layout it finds assembles back.
#[test]
fn pseudo_random_images_traced() {
    let mut random = Random(0x6A09_E667_F3BC_C908);
    for round in 0..800 {
        let cpu = CPUS[round % CPUS.len()];
        let len = 1 + (random.next() % 200) as usize;
        let bank = banks(cpu)[(random.next() % 3) as usize % banks(cpu).len()];
        let origin = bank | (random.next() % (0x1_0000 - len as u64)) as u32;
        let image: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
        let mut dis = Disassembler::new(image.clone(), origin, cpu).unwrap();
        for _ in 0..1 + random.next() % 4 {
            let widths = Widths {
                a16: random.next().is_multiple_of(2),
                x16: random.next().is_multiple_of(2),
            };
            let at = origin + (random.next() % len as u64) as u32;
            dis.add_entry(at, widths).unwrap();
        }
        if random.next().is_multiple_of(3) {
            let start = origin + (random.next() % len as u64) as u32;
            let end = (start + (random.next() % 12) as u32).min(cpu.max_address());
            let long = random.next().is_multiple_of(2);
            dis.add_table(start, end, long, Widths::default()).unwrap();
        }
        if random.next().is_multiple_of(2) {
            let start = origin + (random.next() % len as u64) as u32;
            let end = (start + (random.next() % 8) as u32).min(cpu.max_address());
            dis.add_data(start, end).unwrap();
        }
        check(&dis, cpu, origin, &image);
    }
}

/// A ROM of arbitrary bytes traced across its pieces from arbitrary
/// addresses the mapping places it at: every piece assembles back.
#[test]
fn pseudo_random_roms_traced() {
    let mut random = Random(0xBB67_AE85_84CA_A73B);
    for round in 0..12 {
        let mapping = if round % 2 == 0 {
            Mapping::LoRom
        } else {
            Mapping::HiRom
        };
        let len = 0x8000 * 3 + (random.next() % 0x100) as usize;
        let data: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
        let mut rom = Rom::new(&data, mapping).unwrap();
        rom.trace_vectors();
        for _ in 0..16 {
            // Any bank and address; most are not in the ROM.
            let addr = (random.next() as u32) & 0xFF_FFFF;
            let widths = Widths {
                a16: random.next().is_multiple_of(2),
                x16: random.next().is_multiple_of(2),
            };
            let _ = rom.add_entry(addr, widths);
        }
        let origins = rom.origins();
        let size = if mapping == Mapping::LoRom {
            0x8000
        } else {
            0x1_0000
        };
        for ((source, origin), piece) in rom.sources().iter().zip(&origins).zip(data.chunks(size)) {
            let mut asm = Assembler::new(Cpu::M65816, 0x0300);
            asm.assemble("rom.s", source)
                .unwrap_or_else(|_| panic!("{origin:06x}: {:#?}", asm.diags));
            assert_eq!(
                generate_binary(&asm.result.runs).unwrap(),
                piece,
                "{origin:06x}"
            );
        }
    }
}
