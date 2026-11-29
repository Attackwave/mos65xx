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

use std::collections::{BTreeMap, HashSet};
use std::fmt::{self, Write};

use mos65xx_core::Cpu;
use mos65xx_core::opcodes::{Mode, canonical_opcode};
use mos65xx_core::tokens::is_symbol_name;

use crate::decoder::{Decoded, decode, format_operand};

/// Why an image or a label was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The image does not fit between its origin and `$FFFF`.
    OutOfAddressSpace { origin: u16, len: usize },
    /// The name is not one the assembler accepts for a symbol.
    InvalidName(String),
    /// The name is already given to another address.
    DuplicateName(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::OutOfAddressSpace { origin, len } => write!(
                f,
                "{len} bytes at ${origin:04x} do not fit the 64K address space"
            ),
            Error::InvalidName(name) => write!(f, "`{name}` is not a valid symbol name"),
            Error::DuplicateName(name) => write!(f, "the name `{name}` is used twice"),
        }
    }
}

impl std::error::Error for Error {}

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

/// A linear disassembler over one image.
///
/// The constructor and [`Disassembler::add_label`] reject what could not be
/// assembled again, so [`Disassembler::source`] holds its promise for every
/// value of this type.
pub struct Disassembler {
    data: Vec<u8>,
    origin: u16,
    cpu: Cpu,
    /// Given names, keyed by address.
    labels: BTreeMap<u32, String>,
    /// The same names, to keep them distinct.
    names: HashSet<String>,
}

impl Disassembler {
    /// A disassembler for `data` loaded at `origin`, at the 6502 level.
    /// The image has to end at `$FFFF` or below.
    pub fn new(data: Vec<u8>, origin: u16) -> Result<Self, Error> {
        if usize::from(origin) + data.len() > 0x1_0000 {
            return Err(Error::OutOfAddressSpace {
                origin,
                len: data.len(),
            });
        }
        Ok(Self {
            data,
            origin,
            cpu: Cpu::M6502,
            labels: BTreeMap::new(),
            names: HashSet::new(),
        })
    }

    pub fn set_cpu(&mut self, cpu: Cpu) {
        self.cpu = cpu;
    }

    /// Name an address. The name wins over a generated one, is defined on
    /// the line it falls on and is used for branches to it. Naming an
    /// address again replaces its name. A name has to be a symbol name the
    /// assembler accepts, and no two addresses can share one.
    pub fn add_label(&mut self, addr: u16, name: &str) -> Result<(), Error> {
        if !is_symbol_name(name) {
            return Err(Error::InvalidName(name.to_string()));
        }
        let addr = u32::from(addr);
        if self.labels.get(&addr).is_some_and(|old| old == name) {
            return Ok(());
        }
        if !self.names.insert(name.to_string()) {
            return Err(Error::DuplicateName(name.to_string()));
        }
        if let Some(old) = self.labels.insert(addr, name.to_string()) {
            self.names.remove(&old);
        }
        Ok(())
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
        self.scan(|_, addr, d| {
            starts.push(addr);
            targets.extend(d.and_then(|d| d.target));
        });

        // Pass 2: emit the lines.
        let mut names: BTreeMap<u32, String> = BTreeMap::new();
        for t in targets {
            let generated = format!("L{t:04x}");
            // A given name of the same spelling belongs to another address.
            if starts.binary_search(&t).is_ok() && !self.names.contains(&generated) {
                names.insert(t, generated);
            }
        }
        names.extend(self.labels.clone());
        let mut lines: Vec<DisassembledLine> = Vec::new();
        self.scan(|off, addr, d| {
            let label = names.get(&addr).cloned();
            let as_bytes = |bytes: &[u8]| {
                let list: Vec<String> = bytes.iter().map(|b| format!("${b:02x}")).collect();
                format!(".byte {}", list.join(","))
            };
            lines.push(match d {
                Some(dec) if self.reassembles(&dec) => {
                    let resolve = |t: u32| {
                        names
                            .get(&t)
                            .cloned()
                            .unwrap_or_else(|| format!("${t:04x}"))
                    };
                    DisassembledLine {
                        address: addr,
                        text: line_text(&dec, &resolve),
                        label,
                        target: dec.target,
                        raw_bytes: dec.bytes,
                    }
                }
                Some(dec) => DisassembledLine {
                    address: addr,
                    text: as_bytes(&dec.bytes),
                    label,
                    target: None,
                    raw_bytes: dec.bytes,
                },
                None => DisassembledLine {
                    address: addr,
                    text: as_bytes(&self.data[off..=off]),
                    label,
                    target: None,
                    raw_bytes: vec![self.data[off]],
                },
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

    /// The given names that no line of `lines` carries, with their
    /// addresses: names of addresses outside the image or inside an
    /// instruction. `lines` is what [`Disassembler::disassemble`] returned.
    pub fn unplaced_labels(&self, lines: &[DisassembledLine]) -> Vec<(u32, &str)> {
        self.labels
            .iter()
            .filter(|(addr, _)| lines.binary_search_by_key(*addr, |l| l.address).is_err())
            .map(|(addr, name)| (*addr, name.as_str()))
            .collect()
    }

    /// Render the image as assembler source: an `.org` line, an equate for
    /// every given name that no line carries (a branch may still refer to
    /// it), then labels in column one and instructions indented.
    /// Assembling the result for the same CPU level reproduces the image
    /// byte for byte, at the same address.
    pub fn source(&self) -> String {
        let lines = self.disassemble();
        let mut out = format!(".org ${:04x}\n", self.origin);
        for (addr, name) in self.unplaced_labels(&lines) {
            let _ = writeln!(out, "{name} = ${addr:04x}");
        }
        for line in &lines {
            if let Some(label) = &line.label {
                let _ = writeln!(out, "{label}:");
            }
            let _ = writeln!(out, "        {}", line.text);
        }
        out
    }

    /// Walk the image, calling `f(offset, addr, Some(decoded))` for each
    /// instruction and `f(offset, addr, None)` for each byte the CPU level
    /// does not define.
    fn scan(&self, mut f: impl FnMut(usize, u32, Option<Decoded>)) {
        let mut off = 0;
        while off < self.data.len() {
            // The constructor checked that this stays within 16 bits.
            let addr = u32::from(self.origin) + off as u32;
            let decoded = decode(&self.data, off, addr, self.cpu);
            let len = decoded.as_ref().map_or(1, |d| d.bytes.len());
            f(off, addr, decoded);
            off += len;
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

    fn dis(data: &[u8], origin: u16, cpu: Cpu) -> Disassembler {
        let mut dis = Disassembler::new(data.to_vec(), origin).unwrap();
        dis.set_cpu(cpu);
        dis
    }

    fn texts(dis: &Disassembler) -> Vec<String> {
        dis.disassemble().into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn names_branch_targets() {
        // LDA #$01; BRA +0 (to the NOP); NOP; .byte data after it
        let lines = dis(&[0xA9, 0x01, 0x80, 0x00, 0xEA, 0x22], 0, Cpu::M65C02).disassemble();
        let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(text, ["lda #$01", "bra L0004", "nop", ".byte $22"]);
        assert_eq!(lines[1].label, None);
        assert_eq!(lines[2].label, Some("L0004".into()));
        assert_eq!(lines[1].target, Some(4));
        let addresses: Vec<u32> = lines.iter().map(|l| l.address).collect();
        assert_eq!(addresses, [0, 2, 4, 5]);
    }

    #[test]
    fn given_labels_win() {
        let mut d = dis(&[0x80, 0x02, 0xEA], 0x800, Cpu::M65C02);
        // Target 0x804 lies past the image end: the name is still used in
        // the operand even though no line defines it.
        d.add_label(0x804, "loop").unwrap();
        d.add_label(0x802, "next").unwrap();
        let lines = d.disassemble();
        assert_eq!(lines[0].text, "bra loop");
        assert_eq!(lines[1].label.as_deref(), Some("next"));
        assert_eq!(d.unplaced_labels(&lines), [(0x804, "loop")]);
    }

    #[test]
    fn labels_are_validated() {
        let mut d = dis(&[0xEA], 0, Cpu::M6502);
        for bad in ["", "1up", "two words", "a", "A", "equ", "x+1", "caf\u{e9}"] {
            assert_eq!(
                d.add_label(0, bad),
                Err(Error::InvalidName(bad.into())),
                "{bad}"
            );
        }
        d.add_label(0, "first").unwrap();
        assert_eq!(
            d.add_label(1, "first"),
            Err(Error::DuplicateName("first".into()))
        );
        // The same address again: same name is fine, a new name replaces
        // the old one and frees it.
        d.add_label(0, "first").unwrap();
        d.add_label(0, "second").unwrap();
        d.add_label(1, "first").unwrap();
        assert_eq!(d.disassemble()[0].label.as_deref(), Some("second"));
    }

    #[test]
    fn generated_names_avoid_given_ones() {
        // BNE to $0002, whose generated name would be L0002; that name is
        // given to another address, so the target stays a number.
        let mut d = dis(&[0xD0, 0x00, 0xEA], 0, Cpu::M6502);
        d.add_label(0x10, "L0002").unwrap();
        let lines = d.disassemble();
        assert_eq!(lines[0].text, "bne $0002");
        assert_eq!(lines[1].label, None);
    }

    #[test]
    fn the_image_has_to_fit_the_address_space() {
        assert!(Disassembler::new(vec![0; 0x1_0000], 0).is_ok());
        assert!(Disassembler::new(vec![0; 2], 0xFFFE).is_ok());
        assert_eq!(
            Disassembler::new(vec![0; 2], 0xFFFF).err(),
            Some(Error::OutOfAddressSpace {
                origin: 0xFFFF,
                len: 2
            })
        );
        // The last bytes of the address space keep their own values.
        let d = dis(&[0x02, 0x03, 0x04], 0xFFFD, Cpu::M6502);
        assert_eq!(texts(&d), [".byte $02", ".byte $03", ".byte $04"]);
    }

    #[test]
    fn non_canonical_alias_stays_data() {
        // 0x22 is `jam` on M6502X, but the canonical jam slot is 0x02;
        // printing the mnemonic would not reassemble to 0x22.
        let d = dis(&[0x22], 0, Cpu::M6502X);
        let lines = d.disassemble();
        assert_eq!(lines[0].text, ".byte $22");
        assert_eq!(lines[0].raw_bytes, vec![0x22]);
    }

    #[test]
    fn ambiguous_absolute_operand_stays_data() {
        // LDA $0012 (absolute): printed as `lda $0012` it would reassemble
        // to the zero-page form. LDA $0012,Y has no zero-page form and is
        // safe; so is any address of $100 and above.
        let data = [0xAD, 0x12, 0x00, 0xB9, 0x12, 0x00, 0xAD, 0x00, 0x01];
        assert_eq!(
            texts(&dis(&data, 0, Cpu::M6502)),
            [".byte $ad,$12,$00", "lda $0012,y", "lda $0100"]
        );
    }

    #[test]
    fn source_defines_every_name_it_uses() {
        // BNE to $0803 (mid-instruction), BEQ to $0883 (outside the
        // image), then a line that carries a given name itself.
        let mut d = dis(&[0xD0, 0x01, 0xF0, 0x7F, 0xEA], 0x800, Cpu::M6502);
        d.add_label(0x803, "inside").unwrap();
        d.add_label(0x883, "outside").unwrap();
        d.add_label(0x804, "last").unwrap();
        assert_eq!(
            d.source(),
            ".org $0800\ninside = $0803\noutside = $0883\n        bne inside\n        beq outside\nlast:\n        nop\n"
        );
    }

    #[test]
    fn out_of_image_target_stays_an_address() {
        // BRA -3 from 0x0000 lands at $FFFF: outside the image, so no label.
        assert_eq!(texts(&dis(&[0x80, 0xFD], 0, Cpu::M65C02)), ["bra $ffff"]);
        // A branch at the top of memory to itself is a line and gets one.
        let lines = dis(&[0xD0, 0xFE], 0xFFFE, Cpu::M6502).disassemble();
        assert_eq!(lines[0].text, "bne Lfffe");
        assert_eq!(lines[0].label.as_deref(), Some("Lfffe"));
    }
}
