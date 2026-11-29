//! Fuzz the whole assembler on arbitrary source text: preprocessor,
//! expression evaluator, both passes and all three output writers. Nothing
//! in there may panic, overflow the stack or allocate without bound,
//! whatever the source says.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::{generate_binary, generate_intel_hex, generate_srecord};
use mos65xx_core::Cpu;

const CPUS: [Cpu; 3] = [Cpu::M6502, Cpu::M65C02, Cpu::M6502X];

fuzz_target!(|data: &[u8]| {
    let Some((&selector, text)) = data.split_first() else {
        return;
    };
    let source = String::from_utf8_lossy(text);
    // `.include` and `.incbin` read whatever file the source names; keep
    // the fuzzer off the file system.
    if source.to_ascii_lowercase().contains(".inc") {
        return;
    }
    let mut asm = Assembler::new(CPUS[selector as usize % CPUS.len()], 0);
    if asm.assemble("fuzz.s", &source).is_ok() {
        let runs = &asm.result.runs;
        let _ = generate_binary(runs);
        let _ = generate_srecord(runs, "fuzz.s", 0);
        let _ = generate_intel_hex(runs);
    } else {
        assert!(!asm.diags.is_empty(), "failure without a diagnostic");
    }
});
