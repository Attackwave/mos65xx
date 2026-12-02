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
//! into, in either mode. [`Disassembler::find_tables`] lets tracing find
//! the tables of `JMP (abs,X)` and of dispatchers itself, and
//! [`Disassembler::add_dispatch`] names a dispatcher.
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
//! along each path from the widths of its entry, and `PLP` restores those
//! of the `PHP` before it on the path. The path after a call goes on once
//! the routine is traced, with the widths all its returns (`RTS`, `RTL`)
//! leave; where they disagree, or a `PLP` pulls what the routine did not
//! push, the widths of the call stay and the call gets a [`Warning`].
//! `RTI` and `XCE` are not followed. When two paths reach an instruction with different
//! widths, the first one decides and the other gets a [`Warning`]. Either
//! way the lines assemble back, because [`Disassembler::source`] states
//! the assumed widths with `.a8`/`.a16`/`.i8`/`.i16` wherever they change.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{self, Write};

use mos65xx_core::Cpu;
use mos65xx_core::opcodes::{Mode, Widths, auto_size, canonical_opcode};
use mos65xx_core::tokens::is_symbol_name;

use crate::decoder::{Decoded, decode, format_operand};
use crate::nes::{Latch, Switch};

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
    /// A data range of a ROM that starts and ends in different pieces.
    SplitRange { start: u32, end: u32 },
    /// The header of an iNES file cannot be used, for this reason.
    BadHeader(&'static str),
    /// An iNES mapper whose PRG switching is not known.
    Mapper(u16),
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
            Error::SplitRange { start, end } => write!(
                f,
                "the range {}-{} does not lie within one bank of the ROM",
                address(*start),
                address(*end)
            ),
            Error::BadHeader(why) => write!(f, "iNES header: {why}"),
            Error::Mapper(n) => write!(
                f,
                "iNES mapper {n} is not supported (known: {})",
                crate::nes::Board::KNOWN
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

/// Something tracing found questionable. Except for
/// [`Warning::ReturnWidths`], at the address of an instruction a path
/// leads to: that instruction is not decoded on this path, and the path
/// ends there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Warning {
    /// The routine this call (65816) leads to returns with widths that
    /// differ between its returns or cannot be told; the path after the
    /// call goes on with the widths of the call.
    ReturnWidths { address: u32 },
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
            | Warning::ReturnWidths { address }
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
            Warning::ReturnWidths { .. } => f.write_str(
                "the routine returns with register widths that differ or cannot be told; \
                 assumed unchanged",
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
    hints: Hints,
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
            hints: Hints::default(),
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

    /// The name given for `addr`, if any.
    pub(crate) fn label_at(&self, addr: u32) -> Option<&str> {
        self.labels.get(&addr).map(String::as_str)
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

    /// Switch to tracing mode and follow tables of code pointers that
    /// tracing finds: the table a `JMP (abs,X)` or `JSR (abs,X)` jumps
    /// through, read from its start, and the table behind a call to a
    /// routine that looks like a dispatcher (see [`Findings::dispatchers`]).
    /// A found table runs up to the first pointer that lies in code or
    /// data or leads where code cannot start, and is printed as data.
    pub fn find_tables(&mut self) {
        self.traced = true;
        self.hints.tables = true;
    }

    /// Switch to tracing mode and read every call to the routine at
    /// `addr` as followed by a table of code pointers (three bytes each
    /// with `long`, else two in the bank of the table) instead of code,
    /// as [`Disassembler::find_tables`] reads one.
    pub fn add_dispatch(&mut self, addr: u32, long: bool) -> Result<(), Error> {
        if addr > self.cpu.max_address() {
            return Err(Error::NoSuchAddress {
                address: addr,
                cpu: self.cpu,
            });
        }
        self.traced = true;
        self.hints.dispatchers.push((addr, long));
        Ok(())
    }

    /// What tracing found questionable, ordered by address, one warning
    /// per address. Empty in linear mode.
    pub fn warnings(&self) -> Vec<Warning> {
        self.layout().warnings
    }

    /// The warnings, tables and dispatchers tracing found. Empty in
    /// linear mode.
    pub fn findings(&self) -> Findings {
        let Layout {
            warnings,
            tables,
            dispatchers,
            ..
        } = self.layout();
        Findings {
            warnings,
            tables,
            dispatchers,
        }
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
            trace(self.cpu, &[segment], &self.entries, &self.hints, resolve).remove(0)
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
            ..Layout::default()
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
/// with, the flow targets tracing found, its warnings, and the tables
/// and dispatchers it found.
#[derive(Default)]
pub(crate) struct Layout {
    starts: Vec<Option<Widths>>,
    pub targets: Vec<u32>,
    pub warnings: Vec<Warning>,
    pub tables: Vec<Table>,
    pub dispatchers: Vec<u32>,
}

/// A table of code pointers that tracing found and followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    /// The first and last byte of the table.
    pub start: u32,
    pub end: u32,
    /// Three-byte pointers with their bank, instead of two.
    pub long: bool,
    /// The instruction that leads to it: a `JMP (abs,X)` or `JSR (abs,X)`
    /// through it, or a call to a dispatcher that it follows.
    pub from: u32,
    /// The register widths its targets are traced with, those of the
    /// path that found it.
    pub widths: Widths,
}

/// What tracing found besides the lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Findings {
    /// Ordered by address, one per address.
    pub warnings: Vec<Warning>,
    /// In the order they were found.
    pub tables: Vec<Table>,
    /// Routines that look like dispatchers: they pull the return address
    /// of their call, then jump through memory.
    pub dispatchers: Vec<u32>,
}

/// How tracing looks for code that only a table leads to.
#[derive(Debug, Clone, Default)]
pub(crate) struct Hints {
    /// Follow the tables of `JMP (abs,X)` and `JSR (abs,X)`, and tables
    /// behind calls to routines that look like dispatchers.
    pub tables: bool,
    /// Routines whose calls are followed by a table, with long pointers
    /// when true.
    pub dispatchers: Vec<(u32, bool)>,
    /// How the program switches the banks the bank byte of an address
    /// numbers.
    pub banking: Option<Banking>,
}

/// How writes switch banks, for paths that follow them: the bank byte of
/// the path changes to the bank selected.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Banking {
    pub switch: Switch,
    /// How many there are; a selected bank wraps around.
    pub banks: u32,
    /// The bank byte for a bank that cannot be told, one that reaches
    /// only fixed banks; None to keep the bank byte.
    pub unknown: Option<u32>,
    /// MMC1 with two halves of 16 banks, picked by bit 4 of the first CHR
    /// register: an unknown bank leaves the fixed bank of the half the
    /// path runs in.
    pub halves: bool,
}

impl Banking {
    /// The bank `d` selects, if it writes to a bank register, with the
    /// `values` before it and the board in `latch`. With two halves, a
    /// write that picks the half selects as well, and the bank is the
    /// half and the low bits together.
    fn select(self, d: &Decoded, values: Values, latch: &mut Latch) -> Option<Option<u8>> {
        if !self.halves {
            return self.write(d, values, latch);
        }
        // The code that runs tells the half, and the low bits if it runs
        // in the switched window.
        let bank = (d.addr >> 16) as u8;
        latch.seed(bank, (0x8000..0xC000).contains(&(d.addr as u16)));
        let half = latch.half;
        match self.write(d, values, latch) {
            None if latch.half == half => None,
            Some(None) => Some(None),
            _ => Some(latch.bank()),
        }
    }

    /// The bank `d` selects by writing to the register that holds it.
    fn write(self, d: &Decoded, values: Values, latch: &mut Latch) -> Option<Option<u8>> {
        if matches!(d.mode, Mode::Relative | Mode::BitBranch) && d.mnemonic != "bra" {
            return latch.branch().then_some(None);
        }
        let (addr, value, rmw, sure) = values.written(d)?;
        // MMC1 takes bit 0 of each write, and starts over on bit 7.
        let value = match self.switch {
            Switch::Serial => value.serial(),
            _ => value.full(),
        };
        if sure {
            return self.switch.write(latch, addr, value, rmw);
        }
        // With an unknown index the write may hit any of 256 addresses.
        // Those that do nothing aside, unless all do the same, the bank is
        // unknown, and so is everything the board holds.
        let before = *latch;
        let mut effects = (0..=255)
            .map(|i| {
                let mut after = before;
                let selected = self
                    .switch
                    .write(&mut after, addr.wrapping_add(i), value, rmw);
                (selected, after)
            })
            .filter(|&effect| effect != (None, before));
        let first = effects.next()?;
        if effects.all(|effect| effect == first) {
            *latch = first.1;
            first.0
        } else {
            *latch = Latch::lost();
            Some(None)
        }
    }

    /// `addr` in the bank `selected`. MMC3 places a bank by the window it
    /// is switched into instead, see [`Banking::aim`].
    fn rebank(self, selected: Option<u8>, addr: u32) -> u32 {
        if self.switch == Switch::Select {
            return addr;
        }
        let bank = match (selected, self.unknown) {
            (Some(n), _) => u32::from(n) % self.banks,
            // The fixed bank of the half the path runs in.
            (None, Some(_)) if self.halves => addr >> 16 & 0x10 | 0x0F,
            (None, Some(unknown)) => unknown,
            (None, None) => return addr,
        };
        bank << 16 | addr & 0xFFFF
    }

    /// Where a jump from `from` to `target` goes, with the board in
    /// `latch`. On MMC3 an address in a switched window is in the bank
    /// known there, else in the bank of `from` if that runs in the same
    /// window, else in none the path can follow.
    fn aim(self, latch: &Latch, from: u32, target: u32) -> u32 {
        let low = target as u16;
        if self.switch != Switch::Select || !(0x8000..0xC000).contains(&low) {
            return target;
        }
        let bank = match (latch.bank_at(low), self.unknown) {
            (Some(bank), _) => u32::from(bank) % self.banks,
            (None, _) if from as u16 & 0xE000 == low & 0xE000 => return target,
            (None, Some(unknown)) => unknown,
            (None, None) => return target,
        };
        bank << 16 | target & 0xFFFF
    }
}

/// The bits of a byte a path knows: those set in `known`, with their
/// values in `value`, which is zero where unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Bits {
    known: u8,
    value: u8,
}

impl Bits {
    fn new(known: u8, value: u8) -> Self {
        Bits {
            known,
            value: value & known,
        }
    }

    fn of(byte: Option<u8>) -> Self {
        byte.map_or(Bits::default(), |b| Bits::new(0xFF, b))
    }

    fn full(self) -> Option<u8> {
        (self.known == 0xFF).then_some(self.value)
    }

    /// The byte as MMC1 reads it, if bit 0 is known. Simplification: an
    /// unknown bit 7 counts as clear, as an unknown byte does.
    fn serial(self) -> Option<u8> {
        (self.known & 1 != 0).then_some(self.value & 0x81)
    }

    fn and(self, other: Bits) -> Self {
        let zeros = (self.known & !self.value) | (other.known & !other.value);
        Bits::new(self.known & other.known | zeros, self.value & other.value)
    }

    fn or(self, other: Bits) -> Self {
        let ones = self.value | other.value;
        Bits::new(self.known & other.known | ones, ones)
    }

    fn xor(self, other: Bits) -> Self {
        Bits::new(self.known & other.known, self.value ^ other.value)
    }
}

/// What a path knows of the 8-bit registers: constants loaded and moved
/// around, the bits of A that `and`, `ora` and shifts leave known, the
/// last value stored to RAM, the byte on top of the stack, and what the
/// board remembers between writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Values {
    a: Bits,
    x: Option<u8>,
    y: Option<u8>,
    ram: Option<(u16, Bits)>,
    /// Simplification: one byte, the last pushed; a pull forgets it, so a
    /// second pull in a row gives an unknown value.
    stack: Option<u8>,
    latch: Latch,
}

impl Values {
    /// What both `self` and `other` know alike: a byte or bit only where
    /// they agree, the board only if it is the same.
    fn join(self, other: Values) -> Values {
        fn same<T: PartialEq>(a: Option<T>, b: Option<T>) -> Option<T> {
            if a == b { a } else { None }
        }
        let agree = self.a.known & other.a.known & !(self.a.value ^ other.a.value);
        Values {
            a: Bits::new(agree, self.a.value),
            x: same(self.x, other.x),
            y: same(self.y, other.y),
            ram: same(self.ram, other.ram),
            stack: same(self.stack, other.stack),
            latch: if self.latch == other.latch {
                self.latch
            } else {
                Latch::lost()
            },
        }
    }

    /// The values a routine starts with when called with `self`: the
    /// call pushed its return address over the top of the stack.
    fn called(self) -> Self {
        Values {
            stack: None,
            ..self
        }
    }

    /// The values after `d`. An instruction not known to keep a
    /// register, a call among them, makes all unknown.
    fn after(self, d: &Decoded) -> Self {
        // RAM repeats every $0800 bytes up to $2000.
        let direct = matches!(d.mode, Mode::Zeropage | Mode::Absolute)
            .then(|| operand(d) as u16)
            .map(|addr| if addr < 0x2000 { addr & 0x07FF } else { addr });
        let held = self
            .ram
            .filter(|&(addr, _)| direct == Some(addr))
            .map_or(Bits::default(), |(_, value)| value);
        let imm = match d.mode {
            Mode::Immediate => Bits::of(Some(d.bytes[1])),
            _ => held,
        };
        let acc = d.mode == Mode::Accumulator;
        let step = |v: Option<u8>, by: i8| v.map(|v| v.wrapping_add_signed(by));
        let mut next = self;
        match d.mnemonic {
            "lda" => next.a = imm,
            "ldx" => next.x = imm.full(),
            "ldy" => next.y = imm.full(),
            "tax" => next.x = self.a.full(),
            "tay" => next.y = self.a.full(),
            "txa" => next.a = Bits::of(self.x),
            "tya" => next.a = Bits::of(self.y),
            "inx" => next.x = step(self.x, 1),
            "dex" => next.x = step(self.x, -1),
            "iny" => next.y = step(self.y, 1),
            "dey" => next.y = step(self.y, -1),
            "and" => next.a = self.a.and(imm),
            "ora" => next.a = self.a.or(imm),
            "eor" => next.a = self.a.xor(imm),
            "lsr" if acc => next.a = Bits::new(self.a.known >> 1 | 0x80, self.a.value >> 1),
            "asl" if acc => next.a = Bits::new(self.a.known << 1 | 1, self.a.value << 1),
            "inc" if acc => next.a = Bits::of(step(self.a.full(), 1)),
            "dec" if acc => next.a = Bits::of(step(self.a.full(), -1)),
            "inc" | "dec" | "asl" | "lsr" | "rol" | "ror" | "trb" | "tsb" | "rmb" | "smb"
                if !acc => {}
            "pha" => next.stack = self.a.full(),
            "phx" => next.stack = self.x,
            "phy" => next.stack = self.y,
            "pla" => (next.a, next.stack) = (Bits::of(self.stack), None),
            "plx" => (next.x, next.stack) = (self.stack, None),
            "ply" => (next.y, next.stack) = (self.stack, None),
            "php" | "plp" | "txs" => next.stack = None,
            // The carry is not followed; these change only one register.
            "adc" | "sbc" | "rol" | "ror" => next.a = Bits::default(),
            "tsx" => next.x = None,
            "sta" | "stx" | "sty" | "stz" | "cmp" | "cpx" | "cpy" | "bit" | "nop" | "clc"
            | "sec" | "cli" | "sei" | "cld" | "sed" | "clv" | "jmp" | "bra" => {}
            // A conditional branch among them: it may close a loop, whose
            // later rounds go on with other values than the first.
            _ => {
                next = Values {
                    latch: self.latch,
                    ..Values::default()
                }
            }
        }
        let stored = match d.mnemonic {
            "sta" => Some(self.a),
            "stx" => Some(Bits::of(self.x)),
            "sty" => Some(Bits::of(self.y)),
            "stz" => Some(Bits::of(Some(0))),
            "inc" | "dec" | "asl" | "lsr" | "rol" | "ror" | "trb" | "tsb" | "rmb" | "smb"
                if !acc =>
            {
                Some(Bits::default())
            }
            _ => None,
        };
        if let Some(value) = stored {
            // Simplification: one cell of RAM, the last one written; a
            // write through an index may hit it, so it forgets it.
            next.ram = match (direct, value) {
                (Some(addr), value) if addr < 0x0800 && value.known != 0 => Some((addr, value)),
                (Some(addr), _) if self.ram.is_some_and(|(cell, _)| cell != addr) => self.ram,
                _ => None,
            };
        }
        next
    }

    /// The address `d` writes to, if absolute, the value it writes,
    /// whether it reads and modifies, and whether the address is sure:
    /// with an unknown index it is the base, the first of 256.
    fn written(self, d: &Decoded) -> Option<(u16, Bits, bool, bool)> {
        let index = match d.mode {
            Mode::Absolute => Some(0),
            Mode::AbsoluteX => self.x,
            Mode::AbsoluteY => self.y,
            _ => return None,
        };
        let (value, rmw) = match d.mnemonic {
            "sta" => (self.a, false),
            "stx" => (Bits::of(self.x), false),
            "sty" => (Bits::of(self.y), false),
            "stz" => (Bits::of(Some(0)), false),
            "sax" => (self.a.and(Bits::of(self.x)), false),
            "inc" | "dec" | "asl" | "lsr" | "rol" | "ror" | "trb" | "tsb" | "slo" | "rla"
            | "sre" | "rra" | "dcp" | "isc" => (Bits::default(), true),
            _ => return None,
        };
        let addr = (operand(d) as u16).wrapping_add(u16::from(index.unwrap_or(0)));
        Some((addr, value, rmw, index.is_some()))
    }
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

/// The register widths along a path, with those `PHP` saved.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct State {
    widths: Widths,
    /// Saved by `PHP` on this path and not pulled yet, the latest last.
    pushed: Vec<Widths>,
    /// A `PLP` pulled what the path did not push, so the widths are a
    /// guess from there on.
    lost: bool,
    /// Followed only where banks are switched, see [`Banking`].
    values: Values,
}

/// The most `PHP` a path keeps track of; an older one is forgotten.
const MAX_PUSHED: usize = 16;

impl State {
    fn new(widths: Widths) -> Self {
        State {
            widths,
            pushed: Vec::new(),
            lost: false,
            values: Values::default(),
        }
    }

    /// The state after `d`. A `PLP` restores the widths of its `PHP`; one
    /// without keeps the widths, which is all the path can tell.
    fn after(&self, d: &Decoded) -> Self {
        let mut next = self.clone();
        match d.mnemonic {
            "php" => {
                if next.pushed.len() == MAX_PUSHED {
                    next.pushed.remove(0);
                }
                next.pushed.push(self.widths);
            }
            "plp" => match next.pushed.pop() {
                Some(widths) => next.widths = widths,
                None => next.lost = true,
            },
            _ => next.widths = widths_after(d, self.widths),
        }
        next
    }
}

/// What the returns of a routine leave in one register width flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flag {
    /// No return was found.
    Unseen,
    /// Every return leaves the flag so: 16 bits when true.
    Is(bool),
    /// Returns disagree, or one cannot be told.
    Mixed,
}

impl Flag {
    fn join(self, wide: bool, lost: bool) -> Self {
        match self {
            _ if lost => Flag::Mixed,
            Flag::Unseen => Flag::Is(wide),
            Flag::Is(w) if w == wide => self,
            _ => Flag::Mixed,
        }
    }

    /// The flag after the call, which was made with `wide`: what the
    /// returns agree on, or else unchanged.
    fn apply(self, wide: bool) -> bool {
        match self {
            Flag::Is(w) => w,
            Flag::Unseen | Flag::Mixed => wide,
        }
    }
}

/// The register widths a routine returns with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Returns {
    a: Flag,
    x: Flag,
}

impl Returns {
    const UNSEEN: Returns = Returns {
        a: Flag::Unseen,
        x: Flag::Unseen,
    };
    const MIXED: Returns = Returns {
        a: Flag::Mixed,
        x: Flag::Mixed,
    };

    fn join(self, state: &State) -> Self {
        Returns {
            a: self.a.join(state.widths.a16, state.lost),
            x: self.x.join(state.widths.x16, state.lost),
        }
    }

    fn apply(self, widths: Widths) -> Widths {
        Widths {
            a16: self.a.apply(widths.a16),
            x16: self.x.apply(widths.x16),
        }
    }

    fn mixed(self) -> bool {
        self.a == Flag::Mixed || self.x == Flag::Mixed
    }
}

/// A call whose return path is not followed yet.
struct Call {
    /// The segment of the call, and the call's address in it.
    segment: usize,
    at: u32,
    target: u32,
    /// Where the path goes on, and the state there before the return.
    next: u32,
    state: State,
}

/// The most states one search for the returns of a routine visits, and
/// the most nested calls it follows.
const MAX_WALK: usize = 1 << 14;
const MAX_DEPTH: usize = 64;
/// The most states all searches of one trace visit together. Beyond
/// that, a call is assumed to keep the widths, and says so.
const MAX_WALKS: usize = 1 << 24;
/// The most instructions looked at to tell a dispatcher.
const MAX_PEEK: usize = 32;
/// The most instructions followed through a routine for the bank it
/// selects, along all its ways: enough for a few ways that each make
/// MMC1's five writes to two registers.
const MAX_THROUGH: usize = 256;
/// The most pointers read from one table found by tracing.
const MAX_TABLE: usize = 256;

/// A routine's return widths depend on the return of a pending call,
/// at this segment and offset.
struct Wait((usize, usize));

struct Tracer<'a, R> {
    cpu: Cpu,
    segments: &'a [Segment<'a>],
    resolve: R,
    layouts: Vec<Layout>,
    /// The bytes inside an instruction, per segment.
    code: Vec<Vec<bool>>,
    /// Addresses to go on at, the state there, and whether a name goes
    /// there: entries and targets are named, a fall-through is not.
    work: Vec<(u32, State, bool)>,
    pending: Vec<Call>,
    /// The returns of routines entered with some widths.
    known: HashMap<(u32, Widths), Returns>,
    /// The searches under way, against recursion.
    active: HashSet<(u32, Widths)>,
    walked: usize,
    /// Look for tables, see [`Hints`].
    tables: bool,
    /// The routines given as dispatchers, with long pointers when true.
    dispatch: HashMap<(usize, usize), bool>,
    /// Routines checked for whether they look like dispatchers, see
    /// [`Tracer::peek`].
    peeked: HashMap<(usize, usize), Option<Option<bool>>>,
    /// The bytes marked as data, and the tables found, per segment.
    marked: Vec<Vec<bool>>,
    banking: Option<Banking>,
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
///
/// On the 65816 the path after a call goes on only once the routine is
/// traced, with the widths its returns agree on; `PHP` and `PLP` are
/// followed on the way.
pub(crate) fn trace(
    cpu: Cpu,
    segments: &[Segment],
    entries: &[(u32, Widths)],
    hints: &Hints,
    resolve: impl Fn(u32) -> Option<(usize, usize)>,
) -> Vec<Layout> {
    let dispatch = hints
        .dispatchers
        .iter()
        .filter_map(|&(addr, long)| Some((resolve(addr)?, long)))
        .collect();
    let mut tracer = Tracer {
        cpu,
        segments,
        resolve,
        tables: hints.tables,
        banking: hints.banking,
        dispatch,
        peeked: HashMap::new(),
        marked: segments.iter().map(|s| s.marked.clone()).collect(),
        layouts: segments
            .iter()
            .map(|s| Layout {
                starts: vec![None; s.data.len()],
                ..Layout::default()
            })
            .collect(),
        code: segments.iter().map(|s| vec![false; s.data.len()]).collect(),
        work: entries
            .iter()
            .rev()
            .map(|&(a, w)| (a, State::new(w), true))
            .collect(),
        pending: Vec::new(),
        known: HashMap::new(),
        active: HashSet::new(),
        walked: 0,
    };
    // Each round ends one pending call, and calls are made by decoding
    // instructions: the rounds are bounded by the size of the segments.
    loop {
        tracer.run();
        let Some(call) = tracer.ready() else {
            break;
        };
        tracer.go_on(call);
    }
    let mut layouts = tracer.layouts;
    for layout in &mut layouts {
        layout.warnings.sort_by_key(Warning::address);
        layout.warnings.dedup_by_key(|w| w.address());
    }
    layouts
}

impl<R: Fn(u32) -> Option<(usize, usize)>> Tracer<'_, R> {
    /// Follow the paths of the work list until it is empty.
    fn run(&mut self) {
        // Every step either ends a path or claims bytes no step claimed
        // before, and adds at most two more.
        while let Some((addr, state, named)) = self.work.pop() {
            // A path that leaves the segments is not followed.
            let Some((s, off)) = (self.resolve)(addr) else {
                continue;
            };
            let (segment, layout, code, marked) = (
                &self.segments[s],
                &mut self.layouts[s],
                &mut self.code[s],
                &self.marked[s],
            );
            let at = segment.origin + off as u32;
            if named {
                layout.targets.push(at);
            }
            let widths = state.widths;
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
            let Some(d) = decode(segment.data, off, addr, self.cpu, widths) else {
                warnings.push(if marked[off] {
                    Warning::IntoData { address: at }
                } else if code[off] {
                    Warning::Overlap { address: at }
                } else {
                    Warning::Undefined { address: at }
                });
                continue;
            };
            let end = off + d.bytes.len();
            if marked[off..end].contains(&true) {
                warnings.push(Warning::IntoData { address: at });
                continue;
            }
            if code[off..end].contains(&true) {
                warnings.push(Warning::Overlap { address: at });
                continue;
            }
            layout.starts[off] = Some(widths);
            code[off..end].fill(true);
            let pushed = (self.tables && d.mnemonic == "rts")
                .then(|| {
                    pushed(
                        segment.data,
                        &layout.starts,
                        off,
                        d.addr & !0xFFFF,
                        self.cpu,
                    )
                })
                .flatten();
            let mut next = state.after(&d);
            let (mut target, falls_through) = flow(&d);
            // Where the path goes on, in the bank a write switched to.
            let mut resume = following(&d);
            if let Some(banking) = self.banking {
                next.values = state.values.after(&d);
                let latch = &mut next.values.latch;
                if let Some(selected) = banking.select(&d, state.values, latch) {
                    resume = banking.rebank(selected, resume);
                    target = target.map(|t| banking.rebank(selected, t));
                }
                target = target.map(|t| banking.aim(latch, d.addr, t));
            }
            if let Some(callee) = target.filter(|_| is_call(&d))
                && let Some(sizes) = self.dispatches(callee, next.widths)
            {
                // The routine goes on through the table behind the call.
                self.work.push((callee, State::new(next.widths), true));
                self.read_table(following(&d), sizes, next.widths, s, at);
                continue;
            }
            // The routine returns to an address it pushed.
            match pushed {
                Some(Pushed::Table(p)) => {
                    let (targets, read) = self.table_targets(p, next.widths);
                    self.claim(&read, targets, next.widths);
                }
                Some(Pushed::Jump(to, back)) => {
                    self.work.push((to, State::new(next.widths), true));
                    // A call: the path goes on where the routine returns,
                    // with the widths it returns with.
                    if let Some(back) = back {
                        self.pending.push(Call {
                            segment: s,
                            at,
                            target: to,
                            next: back,
                            state: next.clone(),
                        });
                    }
                }
                None => {}
            }
            if self.tables && d.mode == Mode::IndirectX {
                let table = d.addr & !0xFFFF | operand(&d);
                self.read_table(table, &[2], next.widths, s, at);
            }
            // Only the 65816 can change widths in a routine.
            let call = target.filter(|_| self.cpu == Cpu::M65816 && is_call(&d));
            if let Some(target) = target {
                // A routine starts with no `PHP` of its own, and with the
                // values of the call. A branch target gets the values past
                // the branch, which may close a loop.
                let entered = match call {
                    Some(_) => State::new(next.widths),
                    None if is_call(&d) => State {
                        values: state.values.called(),
                        ..next.clone()
                    },
                    None => next.clone(),
                };
                self.work.push((target, entered, true));
            }
            if falls_through {
                if let Some(callee) = target.filter(|_| call.is_none() && is_call(&d))
                    && let Some(banking) = self.banking
                {
                    match self.through(callee, state.values.called()) {
                        Some((values, selected)) => {
                            next.values = values;
                            if let Some(selected) = selected {
                                resume = banking.rebank(selected, resume);
                            }
                        }
                        None => next.values.latch.forget_banks(),
                    }
                }
                match call {
                    Some(target) => self.pending.push(Call {
                        segment: s,
                        at,
                        target,
                        next: resume,
                        state: next,
                    }),
                    None => self.work.push((resume, next, false)),
                }
            }
        }
    }

    /// The pointer sizes to try for the table behind a call to `callee`,
    /// if it is a dispatcher: given, or found to look like one.
    fn dispatches(&mut self, callee: u32, widths: Widths) -> Option<&'static [u32]> {
        let place = (self.resolve)(callee)?;
        if let Some(&long) = self.dispatch.get(&place) {
            return Some(if long { &[3] } else { &[2] });
        }
        if !self.tables {
            return None;
        }
        let found = match self.peeked.get(&place) {
            Some(&found) => found,
            None => {
                let found = self.peek(callee, widths);
                self.peeked.insert(place, found);
                if found.is_some() {
                    let (s, off) = place;
                    let at = self.segments[s].origin + off as u32;
                    self.layouts[s].dispatchers.push(at);
                }
                found
            }
        };
        Some(match found? {
            Some(true) => &[3],
            Some(false) => &[2],
            // Only the 65816 has long pointers.
            None if self.cpu == Cpu::M65816 => &[2, 3],
            None => &[2],
        })
    }

    /// Whether the routine at `addr` looks like a dispatcher: it pulls
    /// more than it pushed, so the address its call pushed, and then
    /// leaves through a jump through memory, within its first
    /// instructions and without a call or a return. Branches are assumed
    /// not taken; but where a branch leads to a return, the routine may
    /// return as any other and is none. If so, whether its pointers are
    /// long: the loads through a pointer with Y read more than two bytes;
    /// unknown when it reads none that way.
    fn peek(&self, mut addr: u32, widths: Widths) -> Option<Option<bool>> {
        let start = addr;
        let mut state = State::new(widths);
        let mut depth = 0i32;
        let mut pulled = false;
        let mut read = 0;
        for _ in 0..MAX_PEEK {
            let (s, off) = (self.resolve)(addr)?;
            let d = decode(self.segments[s].data, off, addr, self.cpu, state.widths)?;
            if d.mnemonic == "lda" && matches!(d.mode, Mode::IndirectIndexed | Mode::IndirectLongY)
            {
                read += if state.widths.a16 { 2 } else { 1 };
            }
            match d.mnemonic {
                "pla" | "plx" | "ply" | "plp" | "plb" | "pld" => {
                    depth -= 1;
                    pulled |= depth < 0;
                }
                "pha" | "phx" | "phy" | "php" | "phb" | "phd" | "phk" | "pea" | "pei" | "per" => {
                    depth += 1;
                }
                _ => {}
            }
            let (to, falls_through) = flow(&d);
            if matches!(d.mnemonic, "jmp" | "jml")
                && matches!(
                    d.mode,
                    Mode::Indirect | Mode::IndirectX | Mode::AbsoluteIndirectLong
                )
            {
                return (pulled && !self.may_return(start, widths))
                    .then_some((read > 0).then_some(read > 2));
            }
            if is_call(&d) || (to.is_none() && !falls_through) {
                return None;
            }
            state = state.after(&d);
            addr = match (to, falls_through) {
                (Some(to), false) => to,
                _ => following(&d),
            };
        }
        None
    }

    /// Whether a return lies within the first instructions of the routine
    /// at `addr`, along any of the ways its branches take; a call is
    /// assumed to return.
    fn may_return(&self, addr: u32, widths: Widths) -> bool {
        let mut todo = vec![(addr, widths)];
        let mut seen = HashSet::new();
        while let Some((addr, widths)) = todo.pop() {
            if seen.len() == 2 * MAX_PEEK || !seen.insert(addr) {
                continue;
            }
            let Some((s, off)) = (self.resolve)(addr) else {
                continue;
            };
            let Some(d) = decode(self.segments[s].data, off, addr, self.cpu, widths) else {
                continue;
            };
            if matches!(d.mnemonic, "rts" | "rtl") {
                return true;
            }
            let widths = widths_after(&d, widths);
            let (to, falls_through) = flow(&d);
            if !is_call(&d) {
                todo.extend(to.map(|to| (to, widths)));
            }
            if falls_through {
                todo.push((following(&d), widths));
            }
        }
        false
    }

    /// Read the table of code pointers at `start`, which the instruction
    /// at `from` in segment `segment` leads to, with the pointer size of
    /// `sizes` whose pointers cover the most bytes (two bytes on a tie):
    /// mark it as data, and trace its targets with `widths`.
    fn read_table(&mut self, start: u32, sizes: &[u32], widths: Widths, segment: usize, from: u32) {
        let Some((size, (targets, read))) = sizes
            .iter()
            .map(|&size| {
                (
                    size,
                    self.table_targets(Pointers::table(start, size), widths),
                )
            })
            .max_by_key(|(size, (_, read))| (read.len(), *size == 2))
        else {
            return;
        };
        let Some((s, off)) = (self.resolve)(start).filter(|_| !targets.is_empty()) else {
            return;
        };
        let first = self.segments[s].origin + off as u32;
        self.layouts[segment].tables.push(Table {
            start: first,
            end: first + read.len() as u32 - 1,
            long: size == 3,
            from,
            widths,
        });
        self.claim(&read, targets, widths);
    }

    /// Mark the bytes `read` as data and trace `targets` with `widths`.
    fn claim(&mut self, read: &[u32], targets: Vec<u32>, widths: Widths) {
        for &addr in read {
            if let Some((s, off)) = (self.resolve)(addr) {
                self.marked[s][off] = true;
            }
        }
        for target in targets.into_iter().rev() {
            self.work.push((target, State::new(widths), true));
        }
    }

    /// The targets of the pointers `p` and the bytes they take: up to the
    /// first pointer with a byte in code, in data, outside the bank of
    /// the first pointer or in an earlier pointer, or that leads into the
    /// table, where an earlier one leads, or somewhere code cannot start.
    fn table_targets(&self, p: Pointers, widths: Widths) -> (Vec<u32>, Vec<u32>) {
        let bank = p.lo & !0xFFFF;
        let (mut targets, mut read) = (Vec::new(), Vec::new());
        while targets.len() < MAX_TABLE {
            let i = p.stride * targets.len() as u32;
            let bytes = &[p.lo + i, p.hi + i, p.hi + i + 1][..if p.long { 3 } else { 2 }];
            let mut value = 0;
            for &addr in bytes.iter().rev() {
                match (self.resolve)(addr) {
                    Some((s, off))
                        if addr & !0xFFFF == bank
                            && !self.code[s][off]
                            && !self.marked[s][off]
                            && !read.contains(&addr) =>
                    {
                        value = value << 8 | u32::from(self.segments[s].data[off]);
                    }
                    _ => return (targets, read),
                }
            }
            let target = if p.long {
                value
            } else {
                bank | (value + p.plus) & 0xFFFF
            };
            // A table ends where code it leads to starts.
            if read.contains(&target)
                || bytes.contains(&target)
                || targets.iter().any(|t| bytes.contains(t))
                || !self.may_start_code(target, widths)
            {
                break;
            }
            read.extend_from_slice(bytes);
            targets.push(target);
        }
        (targets, read)
    }

    /// Whether code can start at `target`: a byte the segments hold, not
    /// marked as data and not inside an instruction, that decodes to an
    /// instruction other than one that stops or traps.
    fn may_start_code(&self, target: u32, widths: Widths) -> bool {
        let Some((s, off)) = (self.resolve)(target) else {
            return false;
        };
        if self.marked[s][off] || (self.code[s][off] && self.layouts[s].starts[off].is_none()) {
            return false;
        }
        decode(self.segments[s].data, off, target, self.cpu, widths)
            .is_some_and(|d| !matches!(d.mnemonic, "brk" | "cop" | "wdm" | "stp" | "jam"))
    }

    /// The values the routine at `addr` returns with, entered with
    /// `values`, and the last bank it selects, if any: along both ways of
    /// each conditional branch, as flags are not followed, without a
    /// call, and not twice through an instruction with the same values.
    /// Simplification: a way that calls or stops is left out, and so are
    /// those still going when all together have run too long, so the ways
    /// that return decide: what they agree on is known, and the bank if
    /// they select the same. None if no way returns.
    fn through(&self, addr: u32, values: Values) -> Option<(Values, Option<Option<u8>>)> {
        let banking = self.banking?;
        let mut ways = vec![(addr, values, None)];
        let mut seen = HashSet::new();
        let mut ends: Vec<(Values, Option<Option<u8>>)> = Vec::new();
        let mut steps = 0;
        'ways: while let Some((mut addr, mut values, mut selected)) = ways.pop() {
            while seen.insert((addr, values, selected)) {
                steps += 1;
                if steps > MAX_THROUGH {
                    break 'ways;
                }
                let Some(d) = (self.resolve)(addr).and_then(|(s, off)| {
                    decode(
                        self.segments[s].data,
                        off,
                        addr,
                        self.cpu,
                        Widths::default(),
                    )
                }) else {
                    continue 'ways;
                };
                if d.mnemonic == "rts" {
                    ends.push((values, selected));
                    break;
                }
                let (to, falls_through) = flow(&d);
                if is_call(&d) || (to.is_none() && !falls_through) {
                    continue 'ways;
                }
                // Each way has its own values, so a branch keeps them; a
                // loop ends where it repeats them, or on the step limit.
                let mut next = match to.is_some() && falls_through {
                    true => values,
                    false => values.after(&d),
                };
                let switched = banking.select(&d, values, &mut next.latch);
                values = next;
                if let Some(bank) = switched {
                    selected = Some(bank);
                }
                let at = |a| switched.map_or(a, |bank| banking.rebank(bank, a));
                addr = match (to, falls_through) {
                    (Some(to), false) => at(to),
                    (Some(to), true) => {
                        ways.push((at(to), values, selected));
                        at(following(&d))
                    }
                    _ => at(following(&d)),
                };
            }
        }
        let values = ends
            .iter()
            .map(|&(values, _)| values)
            .reduce(Values::join)?;
        // A way that selects nothing keeps the bank the routine runs in.
        // Simplification: one that selects an unknown bank is taken to
        // restore the one it was called in, as routines that switch for a
        // while do, so it leaves the decision to the others; if all do,
        // the bank is unknown.
        let entry = (addr >> 16) as u8;
        let banks: HashSet<u8> = ends
            .iter()
            .filter_map(|&(_, selected)| selected.unwrap_or(Some(entry)))
            .collect();
        let selected = match banks.len() {
            1 if ends.iter().all(|end| end.1.is_none()) => None,
            1 => Some(banks.into_iter().next()),
            _ => Some(None),
        };
        Some((values, selected))
    }

    /// Take the latest pending call, or the call its routine waits on,
    /// and so on, with the widths the routine returns with. A call in a
    /// cycle of waits keeps its widths.
    fn ready(&mut self) -> Option<(Call, Returns)> {
        let waiting: HashMap<(usize, usize), usize> = self
            .pending
            .iter()
            .enumerate()
            .filter_map(|(i, c)| Some(((self.resolve)(c.next)?, i)))
            .collect();
        let mut i = self.pending.len().checked_sub(1)?;
        let mut tried = HashSet::new();
        // Simplification: a cycle (recursion through a pending return) falls
        // back to unchanged widths; precise for routines that keep them.
        let returns = loop {
            if !tried.insert(i) {
                break Returns::UNSEEN;
            }
            let (target, widths) = (self.pending[i].target, self.pending[i].state.widths);
            match self.returns(target, widths, 0, &waiting) {
                Ok(returns) => break returns,
                Err(Wait(at)) => i = waiting[&at],
            }
        };
        Some((self.pending.remove(i), returns))
    }

    /// Go on after `call` with the widths its routine returns with.
    fn go_on(&mut self, (call, returns): (Call, Returns)) {
        if returns.mixed() {
            self.layouts[call.segment]
                .warnings
                .push(Warning::ReturnWidths { address: call.at });
        }
        let mut state = call.state;
        state.widths = returns.apply(state.widths);
        self.work.push((call.next, state, false));
    }

    /// The widths the routine at `target`, entered with `widths`, returns
    /// with, along the instructions tracing decoded. `Wait` when a path
    /// reaches a return of a call that is still pending (in `waiting`).
    fn returns(
        &mut self,
        target: u32,
        widths: Widths,
        depth: usize,
        waiting: &HashMap<(usize, usize), usize>,
    ) -> Result<Returns, Wait> {
        let key = (target, widths);
        if let Some(&returns) = self.known.get(&key) {
            return Ok(returns);
        }
        if self.active.contains(&key) {
            // Simplification: a recursive call is assumed not to change what
            // the routine returns with; exact would need a fixed point.
            return Ok(Returns::UNSEEN);
        }
        if depth == MAX_DEPTH {
            return Ok(Returns::MIXED);
        }
        self.active.insert(key);
        let result = self.walk(target, widths, depth, waiting);
        self.active.remove(&key);
        if let Ok(returns) = result {
            self.known.insert(key, returns);
        }
        result
    }

    fn walk(
        &mut self,
        target: u32,
        widths: Widths,
        depth: usize,
        waiting: &HashMap<(usize, usize), usize>,
    ) -> Result<Returns, Wait> {
        let mut returns = Returns::UNSEEN;
        let mut seen: HashSet<(u32, State)> = HashSet::new();
        let mut stack = vec![(target, State::new(widths))];
        while let Some((addr, state)) = stack.pop() {
            if !seen.insert((addr, state.clone())) {
                continue;
            }
            self.walked += 1;
            if seen.len() > MAX_WALK || self.walked > MAX_WALKS {
                return Ok(Returns::MIXED);
            }
            let Some((s, off)) = (self.resolve)(addr) else {
                continue;
            };
            let Some(decoded_with) = self.layouts[s].starts[off] else {
                if waiting.contains_key(&(s, off)) {
                    return Err(Wait((s, off)));
                }
                // A path tracing ended here.
                continue;
            };
            let Some(d) = decode(self.segments[s].data, off, addr, self.cpu, decoded_with) else {
                continue;
            };
            if matches!(d.mnemonic, "rts" | "rtl") {
                returns = returns.join(&state);
                continue;
            }
            let mut next = state.after(&d);
            let (to, falls_through) = flow(&d);
            match to {
                Some(callee) if is_call(&d) => {
                    let inner = self.returns(callee, next.widths, depth + 1, waiting)?;
                    next.widths = inner.apply(next.widths);
                }
                Some(to) => stack.push((to, next.clone())),
                None => {}
            }
            if falls_through {
                stack.push((following(&d), next));
            }
        }
        Ok(returns)
    }
}

/// Where the pointers of a table lie: pointer `i` takes its low byte from
/// `lo + stride * i`, its high byte from `hi + stride * i` and, if
/// `long`, its bank from the byte after; it leads `plus` bytes further.
#[derive(Clone, Copy)]
struct Pointers {
    lo: u32,
    hi: u32,
    stride: u32,
    long: bool,
    plus: u32,
}

impl Pointers {
    /// A table at `start` of pointers of `size` bytes.
    fn table(start: u32, size: u32) -> Self {
        Self {
            lo: start,
            hi: start + 1,
            stride: size,
            long: size == 3,
            plus: 0,
        }
    }
}

/// Where an `RTS` goes when the traced code right before it pushes the
/// address, one less than the target, high byte first.
enum Pushed {
    /// A pointer from a table, at the index of the path.
    Table(Pointers),
    /// A constant address and, when an address pushed before it is
    /// where that code returns to, that one too.
    Jump(u32, Option<u32>),
}

/// What the traced code right before the `RTS` at `off` in `data`
/// pushes, in `bank`:
/// - `LDA hi,X; PHA; LDA lo,X; PHA` (or with Y) with an 8-bit
///   accumulator, on a CPU without a data bank: a table, of words when
///   `hi` is `lo + 1`, else of low bytes and of high bytes of their own
///   (the 65816 loads from its data bank, which tracing does not know);
/// - `PEA to` (65816), with `PEA back` before it a call that returns to
///   `back`.
fn pushed(
    data: &[u8],
    starts: &[Option<Widths>],
    off: usize,
    bank: u32,
    cpu: Cpu,
) -> Option<Pushed> {
    let before = |n: usize| off.checked_sub(n).map(|at| (at, &data[at..off]));
    let word = |lo: u8, hi: u8| bank | u32::from(u16::from_le_bytes([lo, hi]));
    let next = |lo: u8, hi: u8| bank | u32::from(u16::from_le_bytes([lo, hi]).wrapping_add(1));
    if let Some((at, &[load @ (0xB9 | 0xBD), hl, hh, 0x48, again, ll, lh, 0x48])) = before(8)
        && cpu != Cpu::M65816
        && load == again
        && [at, at + 4]
            .iter()
            .all(|&o| starts[o].is_some_and(|w| !w.a16))
    {
        let (lo, hi) = (word(ll, lh), word(hl, hh));
        return Some(Pushed::Table(Pointers {
            lo,
            hi,
            stride: if hi == lo + 1 { 2 } else { 1 },
            long: false,
            plus: 1,
        }));
    }
    if cpu != Cpu::M65816 {
        return None;
    }
    let back = match before(6) {
        Some((at, &[0xF4, lo, hi, 0xF4, ..])) if starts[at].is_some() => Some(next(lo, hi)),
        _ => None,
    };
    match before(3) {
        Some((at, &[0xF4, lo, hi])) if starts[at].is_some() => {
            Some(Pushed::Jump(next(lo, hi), back))
        }
        _ => None,
    }
}

/// The operand bytes of `d` as one number, low byte first.
fn operand(d: &Decoded) -> u32 {
    d.bytes[1..]
        .iter()
        .rev()
        .fold(0, |value, byte| value << 8 | u32::from(*byte))
}

/// Whether `d` calls a routine that returns behind it.
fn is_call(d: &Decoded) -> bool {
    matches!(d.mnemonic, "jsr" | "jsl")
}

/// The address after `d`. The program counter wraps within its bank.
fn following(d: &Decoded) -> u32 {
    let low = (d.addr as u16).wrapping_add(d.bytes.len() as u16);
    d.addr & !0xFFFF | u32::from(low)
}

/// Where execution goes after `d`: the target it may jump to, and
/// whether it may go on with the next instruction. A jump through memory
/// has no target that can be known without running the program; a call
/// is assumed to return.
fn flow(d: &Decoded) -> (Option<u32>, bool) {
    let bank = d.addr & !0xFFFF;
    let operand = || operand(d);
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
    fn calls_return_with_the_widths_of_their_routine() {
        let entry = [(0x8000, Widths::default())];
        let run = |data: &[u8]| traced(data, 0x8000, Cpu::M65816, &entry);
        // JSR sub; LDA #$1234; RTS; sub: REP #$20; RTS.
        let d = run(&[0x20, 0x07, 0x80, 0xA9, 0x34, 0x12, 0x60, 0xC2, 0x20, 0x60]);
        assert_eq!(texts(&d)[1], "lda #$1234");
        assert!(d.warnings().is_empty());
        // sub: PHP; REP #$20; PLP; RTS keeps the widths of the caller.
        let d = run(&[
            0x20, 0x06, 0x80, 0xA9, 0x12, 0x60, 0x08, 0xC2, 0x20, 0x28, 0x60,
        ]);
        assert_eq!(texts(&d)[1], "lda #$12");
        assert!(d.warnings().is_empty());
        // sub: BEQ +; REP #$20; RTS; +: RTS returns either way, and a
        // PLP without PHP cannot be told: the caller keeps its widths.
        let mixed = [
            0x20, 0x06, 0x80, 0xA9, 0x12, 0x60, 0xF0, 0x03, 0xC2, 0x20, 0x60, 0x60,
        ];
        let lost = [0x20, 0x06, 0x80, 0xA9, 0x12, 0x60, 0x28, 0x60];
        for data in [&mixed[..], &lost] {
            let d = run(data);
            assert_eq!(texts(&d)[1], "lda #$12");
            assert_eq!(d.warnings(), [Warning::ReturnWidths { address: 0x8000 }]);
        }
        // sub: BEQ out; JSR sub; out: REP #$20; RTS calls itself.
        let d = run(&[
            0x20, 0x07, 0x80, 0xA9, 0x34, 0x12, 0x60, 0xF0, 0x03, 0x20, 0x07, 0x80, 0xC2, 0x20,
            0x60,
        ]);
        assert_eq!(texts(&d)[1], "lda #$1234");
        // Other CPU levels have no widths to return.
        let d = traced(
            &[0x20, 0x04, 0x80, 0x60, 0x08, 0x28, 0x60],
            0x8000,
            Cpu::M65C02,
            &entry,
        );
        assert!(d.warnings().is_empty());
    }

    #[test]
    fn tracing_finds_tables() {
        let entry = [(0x8000, Widths::default())];
        // JMP ($8003,X) through a table to RTS and NOP; RTS. The third
        // word points outside the image and ends the table.
        let data = [0x7C, 0x03, 0x80, 0x07, 0x80, 0x08, 0x80, 0x60, 0xEA, 0x60];
        let mut d = traced(&data, 0x8000, Cpu::M65C02, &entry);
        d.find_tables();
        assert_eq!(
            texts(&d),
            [
                "jmp ($8003,x)",
                ".byte $07,$80,$08,$80",
                "rts",
                "nop",
                "rts"
            ]
        );
        let table = Table {
            start: 0x8003,
            end: 0x8006,
            long: false,
            from: 0x8000,
            widths: Widths::default(),
        };
        assert_eq!(d.findings().tables, [table]);

        // The first word leads right behind the table, to ASL A; BRA; RTS.
        // The bytes there would make a third word that leads to the RTS,
        // but they are code the table leads to, so the table ends before.
        let data = [
            0x7C, 0x03, 0x80, 0x07, 0x80, 0x0A, 0x80, 0x0A, 0x80, 0x00, 0x60,
        ];
        let mut d = traced(&data, 0x8000, Cpu::M65C02, &entry);
        d.find_tables();
        assert_eq!(d.findings().tables, [table]);
        assert_eq!(texts(&d)[2], "asl a");
        assert!(d.warnings().is_empty());

        // RTS to a pointer pushed from a table of words one less than
        // their targets: RTS and NOP; RTS. The third word ($EA60) leads
        // outside the image. Then the same with the high bytes in a
        // table of their own, which the low bytes end at.
        for (hi, table) in [
            (0x0C, [0x0E, 0x80, 0x0F, 0x80]),
            (0x0D, [0x0E, 0x0F, 0x80, 0x80]),
        ] {
            let mut data = vec![
                0xA2, 0x00, 0xBD, hi, 0x80, 0x48, 0xBD, 0x0B, 0x80, 0x48, 0x60,
            ];
            data.extend(table);
            data.extend([0x60, 0xEA, 0x60]);
            let mut d = traced(&data, 0x8000, Cpu::M6502, &entry);
            d.find_tables();
            let bytes = format!(
                ".byte ${:02x},${:02x},${:02x},${:02x}",
                table[0], table[1], table[2], table[3]
            );
            assert_eq!(texts(&d)[6..], [bytes.as_str(), "rts", "nop", "rts"]);
            assert!(d.warnings().is_empty());
        }
        // The 65816 loads such a table from its data bank, which tracing
        // does not know: the RTS leads nowhere.
        let mut data = vec![
            0xA2, 0x00, 0xBD, 0x0C, 0x80, 0x48, 0xBD, 0x0B, 0x80, 0x48, 0x60,
        ];
        data.extend([0x0E, 0x80, 0x0F, 0x80, 0x60, 0xEA, 0x60]);
        let mut d = traced(&data, 0x8000, Cpu::M65816, &entry);
        d.find_tables();
        assert_eq!(texts(&d)[5..], ["rts", ".byte $0e,$80,$0f,$80,$60,$ea,$60"]);

        // PEA of where to return to, PEA of where to go, RTS: a call of
        // NOP; RTS that returns to NOP; RTS.
        let data = [
            0xF4, 0x08, 0x80, 0xF4, 0x06, 0x80, 0x60, 0xEA, 0x60, 0xEA, 0x60,
        ];
        let mut d = traced(&data, 0x8000, Cpu::M65816, &entry);
        d.find_tables();
        assert_eq!(texts(&d)[2..], ["rts", "nop", "rts", "nop", "rts"]);
        assert!(d.warnings().is_empty());
        // The return point is decoded with the widths the routine returns
        // with: REP #$20; RTS leaves a 16-bit accumulator.
        #[rustfmt::skip]
        let data = [
            0xF4, 0x08, 0x80, 0xF4, 0x0C, 0x80, 0x60, 0x00, // pea; pea; rts
            0x00, 0xA9, 0x34, 0x12, 0x60,                   // $8009: lda #$1234; rts
            0xC2, 0x20, 0x60,                               // $800d: rep #$20; rts
        ];
        let mut d = traced(&data, 0x8000, Cpu::M65816, &entry);
        d.find_tables();
        assert!(
            texts(&d).contains(&"lda #$1234".to_string()),
            "{:?}",
            texts(&d)
        );
        assert!(d.warnings().is_empty());

        // A routine that pulls its return address on one way and returns
        // on the other is taken for a dispatcher; where no table follows
        // a call, the path goes on behind it.
        #[rustfmt::skip]
        let data = [
            0x20, 0x10, 0xC0, 0xA9, 0xC0, 0x4C, 0x00, 0xC0, // jsr; lda #$c0; jmp
            0, 0, 0, 0, 0, 0, 0, 0,
            0xA5, 0x10, 0xD0, 0x05, 0x68, 0x68,             // $c010: lda $10; bne; pla; pla
            0x6C, 0x00, 0x03, 0x60,                         // jmp ($0300); rts
        ];
        let mut d = traced(&data, 0xC000, Cpu::M6502, &[(0xC000, Widths::default())]);
        d.find_tables();
        assert_eq!(texts(&d)[1], "lda #$c0");

        // JSR to a dispatcher that pulls its return address and jumps
        // through the pointer after it; the words behind the call lead
        // to two RTS, and $0000 ends the table.
        let mut data = vec![0x20, 0x10, 0x80, 0x0A, 0x80, 0x0B, 0x80, 0x00, 0x00, 0x00];
        data.extend([0x60, 0x60, 0x00, 0x00, 0x00, 0x00]);
        data.extend([
            0x68, 0x85, 0x00, 0x68, 0x85, 0x01, 0xA0, 0x01, 0xB1, 0x00, 0x85, 0x02, 0xC8, 0xB1,
            0x00, 0x85, 0x03, 0x6C, 0x02, 0x00,
        ]);
        let mut d = traced(&data, 0x8000, Cpu::M6502, &entry);
        assert_eq!(texts(&d)[1], "asl a");
        d.find_tables();
        let found = d.findings();
        assert_eq!(found.dispatchers, [0x8010]);
        assert_eq!(
            found.tables,
            [Table {
                from: 0x8000,
                ..table
            }]
        );
        let lines = d.disassemble();
        assert_eq!(lines[1].text, ".byte $0a,$80,$0b,$80,$00,$00,$00");
        assert_eq!(lines[2].text, "rts");

        // A dispatcher given with long pointers on the 65816; $60FFFF is
        // outside the image and ends the table.
        let mut data = vec![0x22, 0x10, 0x80, 0x00, 0x09, 0x80, 0x00, 0xFF, 0xFF, 0x60];
        data.extend([0; 6]);
        data.push(0x6B);
        let mut d = traced(&data, 0x8000, Cpu::M65816, &entry);
        d.add_dispatch(0x8010, true).unwrap();
        let found = d.findings();
        assert!(found.dispatchers.is_empty());
        assert_eq!(
            found.tables,
            [Table {
                start: 0x8004,
                end: 0x8006,
                long: true,
                from: 0x8000,
                widths: Widths::default(),
            }]
        );
        assert_eq!(texts(&d)[1..3], [".byte $09,$80,$00,$ff,$ff", "rts"]);
        assert!(d.add_dispatch(0x1_0000, false).is_ok());
        assert!(d.add_dispatch(0x100_0000, false).is_err());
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
