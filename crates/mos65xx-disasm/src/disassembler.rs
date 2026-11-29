//! Two-pass linear disassembler for the 65xx family.
//!
//! Pass 1 decodes the whole image and records the branch targets it finds,
//! so pass 2 can name them (`L0034`) and print the names in the operands
//! instead of raw addresses. Addresses given through [`Disassembler::add_label`]
//! win over the generated names. Decoding is linear: there is no
//! control-flow tracing, so data between code is decoded as instructions.
//!
//! Every line reassembles to the bytes it was decoded from. An opcode in a
//! non-canonical alias slot is therefore printed as `.byte` data, and an
//! address operand whose value alone would make the assembler pick another
//! size carries the prefix that forces its own (`lda a:$0012`).
//! [`Disassembler::source`] renders the lines as a complete source file.
//!
//! # The 65816
//!
//! An image lies in one bank: the origin carries the bank byte, and
//! addresses and branch targets are printed with it.
//!
//! The length of an immediate operand depends on the register widths,
//! which are state of the running program. The disassembler assumes 8-bit
//! registers at the start and follows `REP` and `SEP` in the order of the
//! image, not in the order of execution. Where code reaches a place with
//! other widths than the lines above left, the decoding there is off until
//! the next instruction boundary happens to fit. The lines still assemble
//! back, because [`Disassembler::source`] states the assumed widths with
//! `.a8`/`.a16`/`.i8`/`.i16` wherever they change.

use std::collections::{BTreeMap, HashSet};
use std::fmt::{self, Write};

use mos65xx_core::Cpu;
use mos65xx_core::opcodes::{Widths, auto_size, canonical_opcode};
use mos65xx_core::tokens::is_symbol_name;

use crate::decoder::{Decoded, decode, format_operand};

/// The longest name a label may be given. A name is written out in every
/// line that refers to it, and a bank has room for more than twenty
/// thousand branches to one address: without a bound, a short image and
/// one long name make an output of any size.
pub const MAX_NAME_LEN: usize = 128;

/// The most names an image may be given: one for each address of a bank.
/// With [`MAX_NAME_LEN`] it keeps the source [`Disassembler::source`]
/// writes within what the assembler reads.
pub const MAX_NAMES: usize = 0x1_0000;

/// Why an image or a label was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The image does not fit between its origin and the end of its bank.
    OutOfAddressSpace { origin: u32, len: usize },
    /// The CPU level has no such address: above `$FFFF`, or above
    /// `$FFFFFF` on the 65816.
    NoSuchAddress { address: u32, cpu: Cpu },
    /// The name is not one the assembler accepts for a symbol.
    InvalidName(String),
    /// The name is already given to another address.
    DuplicateName(String),
    /// The name has this many bytes, more than [`MAX_NAME_LEN`].
    NameTooLong(usize),
    /// [`MAX_NAMES`] addresses have a name already.
    TooManyNames,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::OutOfAddressSpace { origin, len } if *origin > 0xFFFF => write!(
                f,
                "{len} bytes at {} do not fit the 64K of their bank",
                address(*origin)
            ),
            Error::OutOfAddressSpace { origin, len } => write!(
                f,
                "{len} bytes at {} do not fit the 64K address space",
                address(*origin)
            ),
            Error::NoSuchAddress { address: a, cpu } => {
                write!(f, "the {cpu} has no address {}", address(*a))
            }
            Error::InvalidName(name) => write!(f, "`{name}` is not a valid symbol name"),
            Error::DuplicateName(name) => write!(f, "the name `{name}` is used twice"),
            Error::NameTooLong(len) => write!(
                f,
                "a name of {len} characters is longer than the {MAX_NAME_LEN} a label may have"
            ),
            Error::TooManyNames => write!(f, "more than {MAX_NAMES} addresses are given a name"),
        }
    }
}

impl std::error::Error for Error {}

/// An address as the assembler reads it: four hex digits, or six with a
/// bank byte.
pub fn address(addr: u32) -> String {
    match addr {
        0..=0xFFFF => format!("${addr:04x}"),
        _ => format!("${addr:06x}"),
    }
}

/// One line of disassembler output.
#[derive(Debug, Clone)]
#[non_exhaustive]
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
    /// The register widths the line was decoded with (65816). The
    /// assembler has to be told when they differ from the line before.
    pub widths: Widths,
}

/// A linear disassembler over one image.
///
/// The constructor and [`Disassembler::add_label`] reject what could not be
/// assembled again, so [`Disassembler::source`] holds its promise for every
/// value of this type.
pub struct Disassembler {
    data: Vec<u8>,
    origin: u32,
    cpu: Cpu,
    /// Given names, keyed by address.
    labels: BTreeMap<u32, String>,
    /// The same names, to keep them distinct.
    names: HashSet<String>,
}

impl Disassembler {
    /// A disassembler for `data` loaded at `origin`, decoded at the level
    /// `cpu`. The origin has to be an address of that CPU, and the image
    /// has to end at `$FFFF` of its bank or below.
    pub fn new(data: Vec<u8>, origin: u32, cpu: Cpu) -> Result<Self, Error> {
        if origin > cpu.max_address() {
            return Err(Error::NoSuchAddress {
                address: origin,
                cpu,
            });
        }
        if (origin & 0xFFFF) as usize + data.len() > 0x1_0000 {
            return Err(Error::OutOfAddressSpace {
                origin,
                len: data.len(),
            });
        }
        Ok(Self {
            data,
            origin,
            cpu,
            labels: BTreeMap::new(),
            names: HashSet::new(),
        })
    }

    /// Name an address. The name wins over a generated one, is defined on
    /// the line it falls on and is used for branches to it. Naming an
    /// address again replaces its name. A name has to be a symbol name the
    /// assembler accepts of at most [`MAX_NAME_LEN`] bytes, no two
    /// addresses can share one, the address has to be one the CPU level
    /// has, and at most [`MAX_NAMES`] addresses can have a name.
    pub fn add_label(&mut self, addr: u32, name: &str) -> Result<(), Error> {
        if addr > self.cpu.max_address() {
            return Err(Error::NoSuchAddress {
                address: addr,
                cpu: self.cpu,
            });
        }
        if name.len() > MAX_NAME_LEN {
            return Err(Error::NameTooLong(name.len()));
        }
        if !is_symbol_name(name) {
            return Err(Error::InvalidName(name.to_string()));
        }
        if self.labels.get(&addr).is_some_and(|old| old == name) {
            return Ok(());
        }
        if self.labels.len() == MAX_NAMES && !self.labels.contains_key(&addr) {
            return Err(Error::TooManyNames);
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
        self.scan(|_, addr, _, d| {
            starts.push(addr);
            targets.extend(d.and_then(|d| d.target));
        });

        // Pass 2: emit the lines.
        let mut names: BTreeMap<u32, String> = BTreeMap::new();
        for t in targets {
            let generated = format!("L{}", &address(t)[1..]);
            // A given name of the same spelling belongs to another address.
            if starts.binary_search(&t).is_ok() && !self.names.contains(&generated) {
                names.insert(t, generated);
            }
        }
        names.extend(self.labels.clone());
        let mut lines: Vec<DisassembledLine> = Vec::new();
        self.scan(|off, addr, widths, d| {
            let label = names.get(&addr).cloned();
            let as_bytes = |bytes: &[u8]| {
                let list: Vec<String> = bytes.iter().map(|b| format!("${b:02x}")).collect();
                format!(".byte {}", list.join(","))
            };
            lines.push(match d {
                Some(dec) if self.reassembles(&dec) => {
                    let resolve = |t: u32| names.get(&t).cloned().unwrap_or_else(|| address(t));
                    DisassembledLine {
                        address: addr,
                        text: self.line_text(&dec, &resolve),
                        label,
                        target: dec.target,
                        raw_bytes: dec.bytes,
                        widths,
                    }
                }
                Some(dec) => DisassembledLine {
                    address: addr,
                    text: as_bytes(&dec.bytes),
                    label,
                    target: None,
                    raw_bytes: dec.bytes,
                    widths,
                },
                None => DisassembledLine {
                    address: addr,
                    text: as_bytes(&self.data[off..=off]),
                    label,
                    target: None,
                    raw_bytes: vec![self.data[off]],
                    widths,
                },
            });
        });
        lines
    }

    /// Whether the assembler encodes the mnemonic and mode of `d` back to
    /// the same opcode.
    fn reassembles(&self, d: &Decoded) -> bool {
        canonical_opcode(self.cpu, d.mnemonic, d.mode) == Some(d.opcode)
    }

    /// The prefix the address operand of `d` needs to keep its size: none
    /// when the assembler picks that size for the value anyway.
    fn size_prefix(&self, d: &Decoded) -> &'static str {
        let Some((family, size)) = d.mode.sizes() else {
            return "";
        };
        let has = family
            .map(|mode| mode.is_some_and(|m| canonical_opcode(self.cpu, d.mnemonic, m).is_some()));
        let value = d.bytes[1..]
            .iter()
            .rev()
            .fold(0, |value, byte| value << 8 | i64::from(*byte));
        if auto_size(value, d.addr, has) == size {
            ""
        } else {
            size.prefix()
        }
    }

    fn line_text(&self, d: &Decoded, resolve: &dyn Fn(u32) -> String) -> String {
        match format_operand(d, resolve) {
            Some(operand) => format!("{} {}{}", d.mnemonic, self.size_prefix(d), operand),
            None => d.mnemonic.to_string(),
        }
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
    /// it), then labels in column one and instructions indented, with a
    /// width directive wherever the assumed register widths change.
    /// Assembling the result for the same CPU level reproduces the image
    /// byte for byte, at the same address.
    pub fn source(&self) -> String {
        let lines = self.disassemble();
        let mut out = format!(".org {}\n", address(self.origin));
        for (addr, name) in self.unplaced_labels(&lines) {
            let _ = writeln!(out, "{name} = {}", address(addr));
        }
        // The assembler starts with 8-bit registers, like the decoding.
        let mut widths = Widths::default();
        for line in &lines {
            if line.widths.a16 != widths.a16 {
                let _ = writeln!(out, "        .a{}", if line.widths.a16 { 16 } else { 8 });
            }
            if line.widths.x16 != widths.x16 {
                let _ = writeln!(out, "        .i{}", if line.widths.x16 { 16 } else { 8 });
            }
            widths = line.widths;
            if let Some(label) = &line.label {
                let _ = writeln!(out, "{label}:");
            }
            let _ = writeln!(out, "        {}", line.text);
        }
        out
    }

    /// Walk the image, calling `f(offset, addr, widths, Some(decoded))` for
    /// each instruction and `f(offset, addr, widths, None)` for each byte
    /// the CPU level does not define. `widths` are the register widths
    /// assumed at that place: 8 bits at the start, then whatever the `REP`
    /// and `SEP` instructions above it leave.
    fn scan(&self, mut f: impl FnMut(usize, u32, Widths, Option<Decoded>)) {
        let mut off = 0;
        let mut widths = Widths::default();
        while off < self.data.len() {
            // The constructor checked that this stays within the bank.
            let addr = self.origin + off as u32;
            let decoded = decode(&self.data, off, addr, self.cpu, widths);
            let len = decoded.as_ref().map_or(1, |d| d.bytes.len());
            let after = match &decoded {
                Some(d) if d.mnemonic == "rep" => widths.after(false, d.bytes[1]),
                Some(d) if d.mnemonic == "sep" => widths.after(true, d.bytes[1]),
                _ => widths,
            };
            f(off, addr, widths, decoded);
            widths = after;
            off += len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dis(data: &[u8], origin: u32, cpu: Cpu) -> Disassembler {
        Disassembler::new(data.to_vec(), origin, cpu).unwrap()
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
    fn names_are_bounded() {
        let mut d = dis(&[0xEA], 0, Cpu::M65816);
        d.add_label(0, &"n".repeat(MAX_NAME_LEN)).unwrap();
        assert_eq!(
            d.add_label(1, &"n".repeat(MAX_NAME_LEN + 1)),
            Err(Error::NameTooLong(MAX_NAME_LEN + 1))
        );
        for addr in 1..MAX_NAMES as u32 {
            d.add_label(addr, &format!("n{addr}")).unwrap();
        }
        assert_eq!(d.add_label(0x7E_0000, "one_more"), Err(Error::TooManyNames));
        // An address that has a name can still get another one.
        d.add_label(5, "five").unwrap();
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
        let new = |len: usize, origin: u32, cpu: Cpu| Disassembler::new(vec![0; len], origin, cpu);
        assert!(new(0x1_0000, 0, Cpu::M6502).is_ok());
        assert!(new(2, 0xFFFE, Cpu::M6502).is_ok());
        assert_eq!(
            new(2, 0xFFFF, Cpu::M6502).err(),
            Some(Error::OutOfAddressSpace {
                origin: 0xFFFF,
                len: 2
            })
        );
        // Only the 65816 has banks, and an image stays in its own.
        let e = new(1, 0x01_0000, Cpu::M65C02).err().unwrap();
        assert_eq!(e.to_string(), "the 65c02 has no address $010000");
        assert!(new(0x1_0000, 0xFF_0000, Cpu::M65816).is_ok());
        assert!(new(1, 0x100_0000, Cpu::M65816).is_err());
        let e = new(2, 0x01_FFFF, Cpu::M65816).err().unwrap();
        assert_eq!(
            e.to_string(),
            "2 bytes at $01ffff do not fit the 64K of their bank"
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
    fn an_operand_keeps_its_size() {
        // LDA $0012 (absolute): printed as `lda $0012` it would reassemble
        // to the zero-page form. LDA $0012,Y has no zero-page form and is
        // safe; so is any address of $100 and above.
        let data = [0xAD, 0x12, 0x00, 0xB9, 0x12, 0x00, 0xAD, 0x00, 0x01];
        assert_eq!(
            texts(&dis(&data, 0, Cpu::M6502)),
            ["lda a:$0012", "lda $0012,y", "lda $0100"]
        );
        // A long operand needs its prefix where the value alone means the
        // zero page, an absolute address or the bank of the code.
        let data = [
            0xAF, 0x12, 0x00, 0x00, 0xAF, 0x34, 0x12, 0x00, 0xAF, 0x34, 0x12, 0x01, 0xBF, 0x34,
            0x12, 0x7E, 0x5C, 0x34, 0x12, 0x00, 0x22, 0x34, 0x12, 0x01,
        ];
        assert_eq!(
            texts(&dis(&data, 0x01_8000, Cpu::M65816)),
            [
                "lda f:$000012",
                "lda f:$001234",
                "lda f:$011234",
                "lda $7e1234,x",
                "jml $001234",
                "jsl $011234"
            ]
        );
    }

    #[test]
    fn register_widths_follow_rep_and_sep() {
        // REP #$30; LDA #$1234; LDX #$5678; SEP #$20; LDA #$12; LDY #$5678
        let data = [
            0xC2, 0x30, 0xA9, 0x34, 0x12, 0xA2, 0x78, 0x56, 0xE2, 0x20, 0xA9, 0x12, 0xA0, 0x78,
            0x56,
        ];
        let d = dis(&data, 0x00_8000, Cpu::M65816);
        assert_eq!(
            texts(&d),
            [
                "rep #$30",
                "lda #$1234",
                "ldx #$5678",
                "sep #$20",
                "lda #$12",
                "ldy #$5678"
            ]
        );
        assert_eq!(
            d.source(),
            "\
.org $8000
        rep #$30
        .a16
        .i16
        lda #$1234
        ldx #$5678
        sep #$20
        .a8
        lda #$12
        ldy #$5678
"
        );
    }

    #[test]
    fn a_bank_is_part_of_every_address() {
        // BNE to itself, BRL to the start, and a branch out of the image.
        let data = [0xD0, 0xFE, 0x82, 0xFB, 0xFF, 0x80, 0x10];
        let mut d = dis(&data, 0x01_8000, Cpu::M65816);
        d.add_label(0x7E_0000, "ram").unwrap();
        assert_eq!(
            d.source(),
            "\
.org $018000
ram = $7e0000
L018000:
        bne L018000
        brl L018000
        bra $018017
"
        );
        assert_eq!(
            d.add_label(0x100_0000, "far"),
            Err(Error::NoSuchAddress {
                address: 0x100_0000,
                cpu: Cpu::M65816
            })
        );
        let mut narrow = dis(&[0xEA], 0, Cpu::M6502);
        assert!(narrow.add_label(0x1_0000, "far").is_err());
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
