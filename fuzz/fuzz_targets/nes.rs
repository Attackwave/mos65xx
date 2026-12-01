//! Fuzz the iNES reader and the NES banks on arbitrary files: what the
//! header accepts has to disassemble, traced or not, into lines that cover
//! the PRG exactly, bank after bank.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_core::Cpu;
use mos65xx_disasm::nes::{Header, Switch};
use mos65xx_disasm::rom::Rom;

fuzz_target!(|data: &[u8]| {
    let [selector, file @ ..] = data else {
        return;
    };
    let Ok(header) = Header::parse(file) else {
        return;
    };
    let Ok(board) = header.board() else {
        return;
    };
    let prg = &file[header.prg.clone()];
    let cpu = if selector & 1 != 0 { Cpu::M6502X } else { Cpu::M6502 };
    let Ok(mut rom) = Rom::nes(prg, board, cpu) else {
        return;
    };
    if let Some(switch) = Switch::of_mapper(header.mapper).filter(|_| selector & 0x20 != 0) {
        rom.switch_banks(switch);
    }
    if selector & 0x80 != 0 {
        rom.trace_vectors();
        if selector & 0x10 != 0 {
            rom.find_tables();
        }
    }
    let origins = rom.origins();
    let mut bytes = Vec::with_capacity(prg.len());
    let mut next = None;
    for line in rom.disassemble() {
        let bank = line.address >> 16;
        if origins.contains(&line.address) {
            next = Some(line.address);
        }
        assert_eq!(Some(line.address), next, "lines are not contiguous");
        assert!(!line.raw_bytes.is_empty());
        next = Some(bank << 16 | (line.address + line.raw_bytes.len() as u32) & 0xFFFF);
        bytes.extend_from_slice(&line.raw_bytes);
    }
    assert_eq!(bytes, prg, "lines do not add up to the PRG");
});
