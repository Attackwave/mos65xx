//! Two-pass linear disassembler for the 65xx family.
//!
//! Pass 1 decodes the whole image and records the branch targets it finds,
//! so pass 2 can name them (`L0034`) and print the names in the operands
//! instead of raw addresses. Addresses given through [`Disassembler::add_label`]
//! win over the generated names. Decoding is linear: there is no
//! control-flow tracing, so data between code is decoded as instructions.
//!
//! Every line reassembles to the bytes it was decoded from. An instruction
//! the assembler would encode differently is therefore printed as `.byte`
//! data: an opcode in a non-canonical alias slot, and an absolute operand
//! below `$100` where the mnemonic also has a zero-page form (the
//! assembler picks the shorter form for such a value).
//! [`Disassembler::source`] renders the lines as a complete source file.

use std::collections::BTreeMap;
use std::fmt::Write;

use mos65xx_core::Cpu;
use mos65xx_core::opcodes::{Mode, canonical_opcode};

use crate::decoder::{Decoded, decode, format_operand};

/// One line of disassembler output.
#[derive(Debug, Clone)]
pub struct DisassembledLine {
    pub address: u32,
    pub raw_bytes: Vec<u8>,
    /// `mnemonic operand` exactly as the assembler accepts it, or a
    /// `.byte $xx,…` line when the opcode is undefined at the CPU level or
    /// the assembler would encode the instruction differently.
    pub text: String,
    /// Label defined at this address (given or generated); print it on its
    /// own line ahead of `text`.
    pub label: Option<String>,
    /// Branch target of this line, if it branches.
    pub target: Option<u32>,
}

pub struct Disassembler {
    data: Vec<u8>,
    origin: u32,
    cpu: Cpu,
    /// Given names, keyed by address.
    labels: BTreeMap<u32, String>,
}

impl Disassembler {
    pub fn new(data: Vec<u8>, origin: u32) -> Self {
        Self {
            data,
            origin,
            cpu: Cpu::M6502,
            labels: BTreeMap::new(),
        }
    }

    pub fn set_cpu(&mut self, cpu: Cpu) {
        self.cpu = cpu;
    }

    /// Name an address. The name wins over a generated one and is emitted
    /// as a definition on the line it falls on.
    pub fn add_label(&mut self, addr: u32, name: String) {
        self.labels.insert(addr, name);
    }

    /// Disassemble the whole image linearly, from `origin` to the end of
    /// `data`.
    pub fn disassemble(&self) -> Vec<DisassembledLine> {
        // Pass 1: record where lines start and which branch targets exist.
        // A target that lands mid-instruction is never a line start, so it
        // cannot be labeled — it stays an absolute address (which still
        // reassembles).
        let mut starts: Vec<u32> = Vec::new();
        let mut targets: Vec<u32> = Vec::new();
        self.scan(|addr, d| {
            starts.push(addr);
            targets.extend(d.and_then(|d| d.target));
        });

        // Pass 2: emit the lines.
        let mut names: BTreeMap<u32, String> = BTreeMap::new();
        for t in targets {
            if starts.binary_search(&t).is_ok() && !self.labels.contains_key(&t) {
                names.insert(t, format!("L{t:04x}"));
            }
        }
        names.extend(self.labels.clone());
        let mut lines: Vec<DisassembledLine> = Vec::new();
        self.scan(|addr, d| {
            let label = names.get(&addr).cloned();
            lines.push(match d {
                Some(dec) if !self.reassembles(&dec) => {
                    let text = format!(
                        ".byte {}",
                        dec.bytes
                            .iter()
                            .map(|b| format!("${b:02x}"))
                            .collect::<Vec<_>>()
                            .join(",")
                    );
                    DisassembledLine {
                        address: addr,
                        raw_bytes: dec.bytes.clone(),
                        text,
                        label,
                        target: None,
                    }
                }
                Some(dec) => {
                    let resolve = |t: u32| {
                        names
                            .get(&t)
                            .cloned()
                            .unwrap_or_else(|| format!("${t:04x}"))
                    };
                    DisassembledLine {
                        address: addr,
                        raw_bytes: dec.bytes.clone(),
                        text: line_text(&dec, &resolve),
                        label,
                        target: dec.target,
                    }
                }
                None => {
                    let b = self.data[addr.saturating_sub(self.origin) as usize];
                    DisassembledLine {
                        address: addr,
                        raw_bytes: vec![b],
                        text: format!(".byte ${b:02x}"),
                        label,
                        target: None,
                    }
                }
            });
        });
        lines
    }

    /// Whether the assembler encodes the printed form of `d` back to the
    /// same bytes.
    fn reassembles(&self, d: &Decoded) -> bool {
        if canonical_opcode(self.cpu, d.mnemonic, d.mode) != Some(d.opcode) {
            return false;
        }
        let zero_page = match d.mode {
            Mode::Absolute => Mode::Zeropage,
            Mode::AbsoluteX => Mode::ZeropageX,
            Mode::AbsoluteY => Mode::ZeropageY,
            _ => return true,
        };
        // A high byte of zero makes the value fit the zero-page form.
        d.bytes[2] != 0 || canonical_opcode(self.cpu, d.mnemonic, zero_page).is_none()
    }

    /// Render the image as assembler source: an `.org` line, labels in
    /// column one, instructions indented. Assembling the result for the
    /// same CPU level reproduces the image byte for byte, provided the
    /// image lies within the 64K address space and the given label names
    /// are distinct identifiers.
    pub fn source(&self) -> String {
        let lines = self.disassemble();
        let mut out = format!(".org ${:04x}\n", self.origin);
        // A given name that no line defines can still appear as a branch
        // target; define it as an equate so the reference resolves.
        for (addr, name) in &self.labels {
            let on_a_line = lines
                .binary_search_by_key(addr, |l| l.address)
                .is_ok_and(|i| lines[i].label.is_some());
            if !on_a_line {
                let _ = writeln!(out, "{name} = ${addr:04x}");
            }
        }
        for line in &lines {
            if let Some(label) = &line.label {
                let _ = writeln!(out, "{label}:");
            }
            let _ = writeln!(out, "        {}", line.text);
        }
        out
    }

    /// Walk the image, calling `f(addr, Some(decoded))` for each
    /// instruction and `f(addr, None)` for each byte the CPU level does not
    /// define.
    fn scan(&self, mut f: impl FnMut(u32, Option<Decoded>)) {
        let mut off = 0;
        while off < self.data.len() {
            let addr = self.origin.wrapping_add(off as u32);
            match decode(&self.data, off, addr, self.cpu) {
                Some(d) => {
                    let len = d.bytes.len();
                    f(addr, Some(d));
                    off += len;
                }
                None => {
                    f(addr, None);
                    off += 1;
                }
            }
        }
    }
}

fn line_text(d: &Decoded, resolve: &dyn Fn(u32) -> String) -> String {
    match format_operand(d, resolve) {
        Some(operand) => format!("{} {}", d.mnemonic, operand),
        None => d.mnemonic.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_branch_targets() {
        // LDA #$01; BRA +0 (to the NOP); NOP; .byte data after it
        let data = vec![0xA9, 0x01, 0x80, 0x00, 0xEA, 0x22];
        let mut dis = Disassembler::new(data, 0);
        dis.set_cpu(Cpu::M65C02);
        let lines = dis.disassemble();
        assert_eq!(lines[0].text, "lda #$01");
        assert_eq!(lines[1].text, "bra L0004");
        assert_eq!(lines[2].text, "nop");
        assert_eq!(lines[3].text, ".byte $22");
        assert_eq!(lines[1].label, None);
        assert_eq!(lines[2].label, Some("L0004".into()));
        assert_eq!(lines[1].target, Some(4));
    }

    #[test]
    fn given_labels_win() {
        let data = vec![0x80, 0x02, 0xEA];
        let mut dis = Disassembler::new(data, 0x800);
        dis.set_cpu(Cpu::M65C02);
        // Target 0x804 lies past the image end: the name is still used in
        // the operand even though no line defines it.
        dis.add_label(0x804, "loop".into());
        let lines = dis.disassemble();
        assert_eq!(lines[0].text, "bra loop");
    }

    #[test]
    fn non_canonical_alias_stays_data() {
        // 0x22 is `jam` on M6502X, but the canonical jam slot is 0x02;
        // printing the mnemonic would not reassemble to 0x22.
        let data = vec![0x22];
        let mut dis = Disassembler::new(data, 0);
        dis.set_cpu(Cpu::M6502X);
        let lines = dis.disassemble();
        assert_eq!(lines[0].text, ".byte $22");
        assert_eq!(lines[0].raw_bytes, vec![0x22]);
    }

    #[test]
    fn ambiguous_absolute_operand_stays_data() {
        // LDA $0012 (absolute): printed as `lda $0012` it would reassemble
        // to the zero-page form. LDA $0012,Y has no zero-page form and is
        // safe; so is any address of $100 and above.
        let data = vec![0xAD, 0x12, 0x00, 0xB9, 0x12, 0x00, 0xAD, 0x00, 0x01];
        let lines = Disassembler::new(data, 0).disassemble();
        let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(text, [".byte $ad,$12,$00", "lda $0012,y", "lda $0100"]);
    }

    #[test]
    fn source_defines_every_name_it_uses() {
        // BNE to $0803 (mid-instruction), BEQ to $0883 (outside the
        // image), then a line that carries a given name itself.
        let mut dis = Disassembler::new(vec![0xD0, 0x01, 0xF0, 0x7F, 0xEA], 0x800);
        dis.add_label(0x803, "inside".into());
        dis.add_label(0x883, "outside".into());
        dis.add_label(0x804, "last".into());
        assert_eq!(
            dis.source(),
            ".org $0800\ninside = $0803\noutside = $0883\n        bne inside\n        beq outside\nlast:\n        nop\n"
        );
    }

    #[test]
    fn out_of_image_target_stays_an_address() {
        // BRA -3 from 0x0000 lands at $FFFF: outside the image, so no label.
        let data = vec![0x80, 0xFD];
        let mut dis = Disassembler::new(data, 0);
        dis.set_cpu(Cpu::M65C02);
        let lines = dis.disassemble();
        assert_eq!(lines[0].text, "bra $ffff");
    }
}
