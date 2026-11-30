//! Two-pass disassembler for the 65xx family.
//!
//! Pass 1 lays out the image and records the branch targets it finds, so
//! pass 2 can name them (`L0034`) and print the names in the operands
//! instead of raw addresses. Addresses given through [`Disassembler::add_label`]
//! win over the generated names.
//!
//! # Linear and tracing mode
//!
//! By default every byte is decoded in the order of the image, so data
//! between code is decoded as instructions. Once an entry is given
//! ([`Disassembler::add_entry`], [`Disassembler::trace_vectors`]) the
//! disassembler follows the control flow from the entries instead: through
//! branches, `JMP`, `JSR`, `JSL` and `JML` to targets in the image, and on
//! after every instruction that can go on. Bytes no path reaches are
//! printed as `.byte` data. What tracing cannot see stays data as well:
//! targets of jumps through memory (`JMP ($1234)`, jump tables, an address
//! pushed for `RTS`), code that a call returns behind its inline data, and
//! code entered only from another image. More entries cover such places,
//! and [`Disassembler::add_table`] reads them from a table of pointers;
//! [`Disassembler::add_data`] marks data that a path would otherwise run
//! into, in either mode.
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
//! which are state of the running program. In linear mode the disassembler
//! assumes 8-bit registers at the start and follows `REP` and `SEP` in the
//! order of the image. Where code reaches a place with other widths than
//! the lines above left, the decoding there is off until the next
//! instruction boundary happens to fit. In tracing mode the widths travel
//! along each path from the widths of its entry. A call is assumed to
//! return with the widths it was made with, and `PLP`, `RTI` and `XCE`
//! are not followed. When two paths reach an instruction with different
//! widths, the first one decides and the other gets a [`Warning`]. Either
//! way the lines assemble back, because [`Disassembler::source`] states
//! the assumed widths with `.a8`/`.a16`/`.i8`/`.i16` wherever they change.

use std::collections::{BTreeMap, HashSet};
use std::fmt::{self, Write};

use mos65xx_core::Cpu;
use mos65xx_core::opcodes::{Mode, Widths, auto_size, canonical_opcode};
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
    /// An entry point outside the image.
    OutsideImage(u32),
    /// A ROM of this many bytes: none, or more than
    /// [`crate::rom::MAX_ROM_BYTES`].
    RomSize(usize),
    /// A data range whose end lies before its start.
    EmptyRange { start: u32, end: u32 },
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
            Error::OutsideImage(a) => write!(f, "the entry {} lies outside the image", address(*a)),
            Error::RomSize(len) => write!(
                f,
                "a ROM of {len} bytes is not one of 1 to {} bytes",
                crate::rom::MAX_ROM_BYTES
            ),
            Error::EmptyRange { start, end } => write!(
                f,
                "the range {}-{} ends before it starts",
                address(*start),
                address(*end)
            ),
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

/// Something tracing found questionable, at the address of an
/// instruction a path leads to. That instruction is not decoded on this
/// path, and the path ends there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warning {
    /// Another path decoded the instruction here with other register
    /// widths, and its decoding is kept.
    WidthConflict {
        address: u32,
        kept: Widths,
        other: Widths,
    },
    /// The address lies inside an instruction of another path, or the
    /// instruction here would run into one.
    Overlap { address: u32 },
    /// The opcode is not defined at the CPU level, or the image ends
    /// inside the instruction.
    Undefined { address: u32 },
    /// The instruction lies in bytes marked as data.
    IntoData { address: u32 },
}

impl Warning {
    pub fn address(&self) -> u32 {
        match *self {
            Warning::WidthConflict { address, .. }
            | Warning::Overlap { address }
            | Warning::Undefined { address }
            | Warning::IntoData { address } => address,
        }
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let widths = |w: &Widths| {
            format!(
                ".a{}/.i{}",
                if w.a16 { 16 } else { 8 },
                if w.x16 { 16 } else { 8 }
            )
        };
        write!(f, "{}: ", address(self.address()))?;
        match self {
            Warning::WidthConflict { kept, other, .. } => write!(
                f,
                "reached with {} but decoded with {}",
                widths(other),
                widths(kept)
            ),
            Warning::Overlap { .. } => f.write_str("overlaps another instruction"),
            Warning::Undefined { .. } => f.write_str("no instruction the CPU level defines"),
            Warning::IntoData { .. } => f.write_str("reaches bytes marked as data"),
        }
    }
}

/// One line of disassembler output.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DisassembledLine {
    pub address: u32,
    pub raw_bytes: Vec<u8>,
    /// `mnemonic operand` exactly as the assembler accepts it, or a
    /// `.byte $xx,…` line for data, for an opcode undefined at the CPU
    /// level, or for an instruction the assembler would encode
    /// differently.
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

/// A disassembler over one image.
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
    /// Ranges marked as data, inclusive.
    marked: Vec<(u32, u32)>,
    /// Where tracing starts, with the widths there.
    entries: Vec<(u32, Widths)>,
    /// Follow the control flow instead of decoding every byte.
    traced: bool,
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
            marked: Vec::new(),
            entries: Vec::new(),
            traced: false,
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

    /// Mark `start..=end` as data: no instruction is decoded there, and in
    /// tracing mode a path that leads there ends with a warning. Parts
    /// outside the image are ignored.
    pub fn add_data(&mut self, start: u32, end: u32) -> Result<(), Error> {
        for addr in [start, end] {
            if addr > self.cpu.max_address() {
                return Err(Error::NoSuchAddress {
                    address: addr,
                    cpu: self.cpu,
                });
            }
        }
        if start > end {
            return Err(Error::EmptyRange { start, end });
        }
        self.marked.push((start, end));
        Ok(())
    }

    /// Start tracing at `addr`, which has to lie in the image, with the
    /// register `widths` the code there expects (the 65816 only; ignored
    /// on the other levels). Any entry switches the disassembler to
    /// tracing mode.
    pub fn add_entry(&mut self, addr: u32, widths: Widths) -> Result<(), Error> {
        if self.offset(addr).is_none() {
            return Err(Error::OutsideImage(addr));
        }
        let widths = if self.cpu == Cpu::M65816 {
            widths
        } else {
            Widths::default()
        };
        self.traced = true;
        self.entries.push((addr, widths));
        Ok(())
    }

    /// Mark `start..=end` as a table of code pointers: the range becomes
    /// data, and every pointer in it whose target lies in the image an
    /// entry with `widths` (the 65816 only). A pointer has two bytes, an
    /// address in the bank of the image, or three with `long`, low byte
    /// first. The pointers lie at `start`, `start + 2` (or `+ 3`) and so
    /// on; those the image does not hold in full are skipped.
    /// Switches to tracing mode and returns the number of entries added.
    pub fn add_table(
        &mut self,
        start: u32,
        end: u32,
        long: bool,
        widths: Widths,
    ) -> Result<usize, Error> {
        self.add_data(start, end)?;
        self.traced = true;
        let widths = if self.cpu == Cpu::M65816 {
            widths
        } else {
            Widths::default()
        };
        let size: u32 = if long { 3 } else { 2 };
        let bank = self.origin & !0xFFFF;
        let mut added = 0;
        let Some(last) = (self.origin + self.data.len() as u32).checked_sub(1) else {
            return Ok(0);
        };
        let last = end.min(last);
        // The first pointer that starts in the image.
        let mut at = start + self.origin.saturating_sub(start).div_ceil(size) * size;
        while at + size - 1 <= last {
            let off = (at - self.origin) as usize;
            let value = self.data[off..off + size as usize]
                .iter()
                .rev()
                .fold(0, |value, byte| value << 8 | u32::from(*byte));
            let target = if long { value } else { bank | value };
            if self.offset(target).is_some() {
                self.entries.push((target, widths));
                added += 1;
            }
            at += size;
        }
        Ok(added)
    }

    /// Switch to tracing mode and add the interrupt vectors of bank zero
    /// that the image holds as entries, with 8-bit registers. A vector
    /// that points outside the image or into the vector table is skipped.
    /// Returns the addresses added.
    pub fn trace_vectors(&mut self) -> Vec<u32> {
        self.traced = true;
        let added = vector_targets(self.cpu, |addr| self.offset(addr).map(|off| self.data[off]));
        self.entries
            .extend(added.iter().map(|&target| (target, Widths::default())));
        added
    }

    /// What tracing found questionable, ordered by address, one warning
    /// per address. Empty in linear mode.
    pub fn warnings(&self) -> Vec<Warning> {
        self.layout().warnings
    }

    /// The offset of `addr` in the image, if the image holds it.
    fn offset(&self, addr: u32) -> Option<usize> {
        let off = addr.checked_sub(self.origin)? as usize;
        (off < self.data.len()).then_some(off)
    }

    /// Where instructions start, and with which widths.
    fn layout(&self) -> Layout {
        let marked = self.marked();
        if self.traced {
            let segment = Segment {
                data: &self.data,
                origin: self.origin,
                marked,
            };
            let resolve = |addr| self.offset(addr).map(|off| (0, off));
            trace(self.cpu, &[segment], &self.entries, resolve).remove(0)
        } else {
            self.linear(&marked)
        }
    }

    /// Which bytes of the image are marked as data.
    pub(crate) fn marked(&self) -> Vec<bool> {
        let len = self.data.len();
        let mut marked = vec![false; len];
        let Some(last) = (self.origin + len as u32).checked_sub(1) else {
            return marked;
        };
        for &(start, end) in &self.marked {
            let (start, end) = (start.max(self.origin), end.min(last));
            if start <= end {
                marked[(start - self.origin) as usize..=(end - self.origin) as usize].fill(true);
            }
        }
        marked
    }

    pub(crate) fn data(&self) -> &[u8] {
        &self.data
    }

    pub(crate) fn origin(&self) -> u32 {
        self.origin
    }

    /// Decode every byte that is not marked as data, in the order of the
    /// image. The widths follow `REP` and `SEP` in that order.
    fn linear(&self, marked: &[bool]) -> Layout {
        let mut starts = vec![None; self.data.len()];
        let mut off = 0;
        let mut widths = Widths::default();
        while off < self.data.len() {
            // The constructor checked that this stays within the bank.
            let addr = self.origin + off as u32;
            let decoded = decode(&self.data, off, addr, self.cpu, widths)
                .filter(|d| !marked[off..off + d.bytes.len()].contains(&true));
            match decoded {
                Some(d) => {
                    starts[off] = Some(widths);
                    widths = widths_after(&d, widths);
                    off += d.bytes.len();
                }
                None => off += 1,
            }
        }
        Layout {
            starts,
            targets: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Disassemble the whole image, from `origin` to the end of `data`:
    /// linearly, or in tracing mode along the control flow.
    pub fn disassemble(&self) -> Vec<DisassembledLine> {
        self.disassemble_with(self.layout())
    }

    /// The lines of the image laid out as `layout` says.
    pub(crate) fn disassemble_with(&self, layout: Layout) -> Vec<DisassembledLine> {
        let Layout {
            starts,
            mut targets,
            ..
        } = layout;
        let len = self.data.len();
        let decode_at = |off: usize| {
            let widths = starts[off]?;
            let addr = self.origin + off as u32;
            decode(&self.data, off, addr, self.cpu, widths)
        };

        // Pass 1: find the branch targets, and the bytes inside an
        // instruction. A target there cannot be labeled; it stays an
        // absolute address (which still reassembles).
        let mut inside = vec![false; len];
        for off in 0..len {
            if let Some(d) = decode_at(off) {
                targets.extend(d.target);
                inside[off + 1..off + d.bytes.len()].fill(true);
            }
        }

        // Pass 2: emit the lines. A run of data bytes ends at a name, so
        // that the name can be defined there.
        let mut names: BTreeMap<u32, String> = BTreeMap::new();
        for t in targets {
            let generated = format!("L{}", &address(t)[1..]);
            // A given name of the same spelling belongs to another address.
            if self.offset(t).is_some_and(|off| !inside[off]) && !self.names.contains(&generated) {
                names.insert(t, generated);
            }
        }
        names.extend(self.labels.clone());
        let as_bytes = |bytes: &[u8]| {
            let list: Vec<String> = bytes.iter().map(|b| format!("${b:02x}")).collect();
            format!(".byte {}", list.join(","))
        };
        let mut lines: Vec<DisassembledLine> = Vec::new();
        let mut widths = Widths::default();
        let mut off = 0;
        while off < len {
            let addr = self.origin + off as u32;
            let label = names.get(&addr).cloned();
            if let Some(dec) = decode_at(off) {
                widths = starts[off].unwrap_or_default();
                off += dec.bytes.len();
                let text = if self.reassembles(&dec) {
                    let resolve = |t: u32| names.get(&t).cloned().unwrap_or_else(|| address(t));
                    self.line_text(&dec, &resolve)
                } else {
                    as_bytes(&dec.bytes)
                };
                lines.push(DisassembledLine {
                    address: addr,
                    text,
                    label,
                    target: dec.target.filter(|_| self.reassembles(&dec)),
                    raw_bytes: dec.bytes,
                    widths,
                });
            } else {
                let start = off;
                off += 1;
                while off < len
                    && off - start < DATA_PER_LINE
                    && starts[off].is_none()
                    && !names.contains_key(&(self.origin + off as u32))
                {
                    off += 1;
                }
                let bytes = self.data[start..off].to_vec();
                lines.push(DisassembledLine {
                    address: addr,
                    text: as_bytes(&bytes),
                    label,
                    target: None,
                    raw_bytes: bytes,
                    widths,
                });
            }
        }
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
        self.source_with(self.layout())
    }

    /// The source of the image laid out as `layout` says.
    pub(crate) fn source_with(&self, layout: Layout) -> String {
        let lines = self.disassemble_with(layout);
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
}

/// The most data bytes on one `.byte` line.
const DATA_PER_LINE: usize = 8;

/// The instruction starts of an image with the widths they are decoded
/// with, the flow targets tracing found, and its warnings.
pub(crate) struct Layout {
    starts: Vec<Option<Widths>>,
    targets: Vec<u32>,
    pub warnings: Vec<Warning>,
}

/// The register widths after `d`, which started with `widths`.
fn widths_after(d: &Decoded, widths: Widths) -> Widths {
    match d.mnemonic {
        "rep" => widths.after(false, d.bytes[1]),
        "sep" => widths.after(true, d.bytes[1]),
        _ => widths,
    }
}

/// The targets of the interrupt vectors of bank zero that `read` holds,
/// each once, in the order of the vectors: those that point to a byte
/// `read` holds and not into the vector table.
pub(crate) fn vector_targets(cpu: Cpu, read: impl Fn(u32) -> Option<u8>) -> Vec<u32> {
    let (table, first): (&[u32], u32) = if cpu == Cpu::M65816 {
        // Native COP, BRK, ABORT, NMI, IRQ; emulation COP, ABORT, NMI,
        // RESET, IRQ/BRK.
        (
            &[
                0xFFE4, 0xFFE6, 0xFFE8, 0xFFEA, 0xFFEE, 0xFFF4, 0xFFF8, 0xFFFA, 0xFFFC, 0xFFFE,
            ],
            0xFFE0,
        )
    } else {
        (&[0xFFFA, 0xFFFC, 0xFFFE], 0xFFFA)
    };
    let mut targets = Vec::new();
    for &vector in table {
        let (Some(low), Some(high)) = (read(vector), read(vector + 1)) else {
            continue;
        };
        let target = u32::from(u16::from_le_bytes([low, high]));
        if target < first && read(target).is_some() && !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// An image that tracing covers, alone or among others.
pub(crate) struct Segment<'a> {
    pub data: &'a [u8],
    pub origin: u32,
    /// Which bytes are marked as data.
    pub marked: Vec<bool>,
}

/// Follow the control flow from `entries` through `segments`, which
/// `resolve` maps addresses to: a segment and an offset in it, or none
/// for an address no segment holds. Returns a layout for each segment,
/// in which every byte no path reaches stays data.
///
/// The first path to reach a byte decides how it is decoded; the work
/// list runs depth first, so the order of the entries and the
/// fall-through before the branch target decide. An instruction is
/// decoded at the address it is reached by, so a jump keeps the bank the
/// code runs in when a segment can be reached through several banks;
/// labels and warnings take the address of the segment.
pub(crate) fn trace(
    cpu: Cpu,
    segments: &[Segment],
    entries: &[(u32, Widths)],
    resolve: impl Fn(u32) -> Option<(usize, usize)>,
) -> Vec<Layout> {
    let mut layouts: Vec<Layout> = segments
        .iter()
        .map(|s| Layout {
            starts: vec![None; s.data.len()],
            targets: Vec::new(),
            warnings: Vec::new(),
        })
        .collect();
    let mut code: Vec<Vec<bool>> = segments.iter().map(|s| vec![false; s.data.len()]).collect();
    // Entries and targets are named; a fall-through is not.
    let mut work: Vec<(u32, Widths, bool)> =
        entries.iter().rev().map(|&(a, w)| (a, w, true)).collect();
    // Every step either ends a path or claims bytes no step claimed
    // before, and pushes at most two more: the loop is bounded by the
    // size of the segments.
    while let Some((addr, widths, named)) = work.pop() {
        // A path that leaves the segments is not followed.
        let Some((s, off)) = resolve(addr) else {
            continue;
        };
        let (segment, layout, code) = (&segments[s], &mut layouts[s], &mut code[s]);
        let at = segment.origin + off as u32;
        if named {
            layout.targets.push(at);
        }
        let warnings = &mut layout.warnings;
        if let Some(kept) = layout.starts[off] {
            if kept != widths {
                warnings.push(Warning::WidthConflict {
                    address: at,
                    kept,
                    other: widths,
                });
            }
            continue;
        }
        let Some(d) = decode(segment.data, off, addr, cpu, widths) else {
            warnings.push(if segment.marked[off] {
                Warning::IntoData { address: at }
            } else if code[off] {
                Warning::Overlap { address: at }
            } else {
                Warning::Undefined { address: at }
            });
            continue;
        };
        let end = off + d.bytes.len();
        if segment.marked[off..end].contains(&true) {
            warnings.push(Warning::IntoData { address: at });
            continue;
        }
        if code[off..end].contains(&true) {
            warnings.push(Warning::Overlap { address: at });
            continue;
        }
        layout.starts[off] = Some(widths);
        code[off..end].fill(true);
        let next = widths_after(&d, widths);
        let (target, falls_through) = flow(&d);
        if let Some(target) = target {
            work.push((target, next, true));
        }
        if falls_through {
            // The program counter wraps within its bank.
            let low = (addr as u16).wrapping_add(d.bytes.len() as u16);
            work.push((addr & !0xFFFF | u32::from(low), next, false));
        }
    }
    for layout in &mut layouts {
        layout.warnings.sort_by_key(Warning::address);
        layout.warnings.dedup_by_key(|w| w.address());
    }
    layouts
}

/// Where execution goes after `d`: the target it may jump to, and
/// whether it may go on with the next instruction. A jump through memory
/// has no target that can be known without running the program; a call
/// is assumed to return.
fn flow(d: &Decoded) -> (Option<u32>, bool) {
    let bank = d.addr & !0xFFFF;
    let operand = || {
        d.bytes[1..]
            .iter()
            .rev()
            .fold(0, |value, byte| value << 8 | u32::from(*byte))
    };
    match (d.mnemonic, d.mode) {
        // PER pushes an address; it does not go there.
        ("per", _) => (None, true),
        (m, Mode::Relative | Mode::RelativeLong | Mode::BitBranch) => {
            (d.target, !matches!(m, "bra" | "brl"))
        }
        ("jmp", Mode::Absolute) => (Some(bank | operand()), false),
        ("jsr", Mode::Absolute) => (Some(bank | operand()), true),
        ("jmp" | "jml", Mode::AbsoluteLong) => (Some(operand()), false),
        ("jsr" | "jsl", Mode::AbsoluteLong) => (Some(operand()), true),
        ("jmp" | "jml" | "rts" | "rti" | "rtl" | "brk" | "stp" | "jam", _) => (None, false),
        _ => (None, true),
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
        assert_eq!(texts(&d), [".byte $02,$03,$04"]);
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

    /// The source of `d`, which has to assemble back to `data` at `origin`.
    fn traced(data: &[u8], origin: u32, cpu: Cpu, entries: &[(u32, Widths)]) -> Disassembler {
        let mut d = dis(data, origin, cpu);
        for &(addr, widths) in entries {
            d.add_entry(addr, widths).unwrap();
        }
        d
    }

    #[test]
    fn tracing_keeps_data_out_of_the_code() {
        // JSR sub; JMP skip; .byte $ff,$a9; skip: RTS; sub: LDA #$01; RTS;
        // then two bytes no path reaches.
        let data = [
            0x20, 0x09, 0x08, 0x4C, 0x08, 0x08, 0xFF, 0xA9, 0x60, 0xA9, 0x01, 0x60, 0xA9, 0x02,
        ];
        let d = traced(&data, 0x800, Cpu::M6502, &[(0x800, Widths::default())]);
        assert_eq!(
            d.source(),
            ".org $0800
L0800:
        jsr $0809
        jmp $0808
        .byte $ff,$a9
L0808:
        rts
L0809:
        lda #$01
        rts
        .byte $a9,$02
"
        );
        assert!(d.warnings().is_empty());
    }

    #[test]
    fn widths_travel_along_paths() {
        // REP #$20; BEQ wide; SEP #$20; LDA #$12; RTS; wide: LDA #$1234; RTS.
        // In image order the wide load would follow the 8-bit one.
        let data = [
            0xC2, 0x20, 0xF0, 0x05, 0xE2, 0x20, 0xA9, 0x12, 0x60, 0xA9, 0x34, 0x12, 0x60,
        ];
        let d = traced(
            &data,
            0x01_8000,
            Cpu::M65816,
            &[(0x01_8000, Widths::default())],
        );
        assert_eq!(
            texts(&d),
            [
                "rep #$20",
                "beq L018009",
                "sep #$20",
                "lda #$12",
                "rts",
                "lda #$1234",
                "rts"
            ]
        );
        // The same entry with 16-bit index registers keeps them.
        let x16 = Widths {
            a16: false,
            x16: true,
        };
        let d = traced(
            &[0xA2, 0x34, 0x12, 0x60],
            0x8000,
            Cpu::M65816,
            &[(0x8000, x16)],
        );
        assert_eq!(texts(&d), ["ldx #$1234", "rts"]);
    }

    #[test]
    fn tracing_warns_where_paths_disagree() {
        // Entry 1 with 8-bit A: LDA #$xx; RTS at $8002. Entry 2 reaches the
        // same LDA with a 16-bit accumulator. Entry 3 lands inside it,
        // entry 4 on an undefined opcode, entry 5 in marked data.
        let wide = Widths {
            a16: true,
            x16: false,
        };
        let data = [0xA9, 0x12, 0x60, 0x02, 0xEA, 0x60];
        let mut d = traced(
            &data,
            0x8000,
            Cpu::M6502,
            &[(0x8000, Widths::default()), (0x8001, Widths::default())],
        );
        d.add_entry(0x8003, Widths::default()).unwrap();
        d.add_entry(0x8004, Widths::default()).unwrap();
        d.add_data(0x8004, 0x8004).unwrap();
        assert_eq!(
            d.warnings(),
            [
                Warning::Overlap { address: 0x8001 },
                Warning::Undefined { address: 0x8003 },
                Warning::IntoData { address: 0x8004 },
            ]
        );
        // The names of the entries split the data.
        assert_eq!(texts(&d), ["lda #$12", "rts", ".byte $02", ".byte $ea,$60"]);
        let d = traced(
            &[0xA9, 0x12, 0x60],
            0x8000,
            Cpu::M65816,
            &[(0x8000, Widths::default()), (0x8000, wide)],
        );
        assert_eq!(
            d.warnings()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["$8000: reached with .a16/.i8 but decoded with .a8/.i8"]
        );
    }

    #[test]
    fn vectors_are_entries() {
        // RESET at $FFF0: JMP $FFF5 ($FFF3 is data); NMI and IRQ point
        // outside the image and into the vector table.
        let mut data = vec![0x4C, 0xF5, 0xFF, 0x00, 0x00, 0x40];
        data.extend([0x00, 0x00, 0x00, 0x00]);
        data.extend([0x00, 0x10, 0xF0, 0xFF, 0xFC, 0xFF]);
        let mut d = dis(&data, 0xFFF0, Cpu::M6502);
        assert_eq!(d.trace_vectors(), [0xFFF0]);
        assert_eq!(
            texts(&d),
            [
                "jmp $fff5",
                ".byte $00,$00",
                "rti",
                ".byte $00,$00,$00,$00,$00,$10,$f0,$ff",
                ".byte $fc,$ff"
            ]
        );
        assert_eq!(d.disassemble()[2].label.as_deref(), Some("Lfff5"));
        // Vectors exist in bank zero only.
        let mut far = dis(&data, 0x01_FFF0, Cpu::M65816);
        assert!(far.trace_vectors().is_empty());
        assert!(texts(&far).iter().all(|t| t.starts_with(".byte")));
    }

    #[test]
    fn marked_data_works_in_linear_mode() {
        let mut d = dis(&[0xA9, 0x01, 0xA9, 0x02, 0xEA], 0x800, Cpu::M6502);
        d.add_data(0x801, 0x802).unwrap();
        // The undefined opcode $02 joins the marked bytes.
        assert_eq!(texts(&d), [".byte $a9,$01,$a9,$02", "nop"]);
        assert_eq!(
            d.add_data(0x900, 0x8FF),
            Err(Error::EmptyRange {
                start: 0x900,
                end: 0x8FF
            })
        );
        assert_eq!(
            d.add_entry(0x805, Widths::default()),
            Err(Error::OutsideImage(0x805))
        );
    }

    #[test]
    fn tables_of_pointers_are_entries() {
        // RTS; NOP; RTS; then a word table at $018003 to the first RTS,
        // to the NOP and out of the image, and a long table at $018009 to
        // the NOP, out of the image, and a pointer the image end cuts.
        let data = [
            0x60, 0xEA, 0x60, 0x00, 0x80, 0x01, 0x80, 0x00, 0x90, 0x01, 0x80, 0x01, 0x00, 0x00,
            0x02, 0x05, 0x80,
        ];
        let mut d = dis(&data, 0x01_8000, Cpu::M65816);
        let none = Widths::default();
        assert_eq!(d.add_table(0x01_8003, 0x01_8008, false, none), Ok(2));
        assert_eq!(d.add_table(0x01_8009, 0x01_80FF, true, none), Ok(1));
        assert!(d.warnings().is_empty());
        assert_eq!(
            texts(&d),
            [
                "rts",
                "nop",
                "rts",
                ".byte $00,$80,$01,$80,$00,$90,$01,$80",
                ".byte $01,$00,$00,$02,$05,$80"
            ]
        );
        // A table that starts before the image: its pointers stay aligned
        // to its start, and the first one in the image is at $018000.
        let mut d = dis(&[0x02, 0x80, 0x60], 0x01_8000, Cpu::M65816);
        assert_eq!(d.add_table(0x01_7FFE, 0x01_8001, false, none), Ok(1));
        assert_eq!(texts(&d), [".byte $02,$80", "rts"]);
    }
}
