//! Fuzz the whole assembler on arbitrary source text: preprocessor,
//! expression evaluator, both passes and all three output writers. Nothing
//! in there may panic, overflow the stack or allocate without bound,
//! whatever the source says.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::{generate_binary, generate_intel_hex, generate_srecord};
use mos65xx_core::Cpu;

const CPUS: [Cpu; 4] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X, Cpu::M65816];

fuzz_target!(|data: &[u8]| {
    let Some((&selector, text)) = data.split_first() else {
        return;
    };
    let source = String::from_utf8_lossy(text);
    let mut asm = Assembler::new(CPUS[selector as usize % CPUS.len()], 0);
    // `.include` and `.incbin` are errors now: the fuzzer stays off the
    // file system, whatever spelling a source finds for them.
    asm.file_access = false;
    if asm.assemble("fuzz.s", &source).is_ok() {
        // What assembled has to be writable in every format.
        let runs = &asm.result.runs;
        let image = generate_binary(runs).expect("binary");
        assert!(image.len() >= asm.result.byte_count);
        generate_srecord(runs, "fuzz.s", 0).expect("srecord");
        generate_intel_hex(runs).expect("intel hex");
    } else {
        assert!(!asm.diags.is_empty(), "failure without a diagnostic");
    }
});
