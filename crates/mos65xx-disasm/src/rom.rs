//! A cartridge ROM of the 65816 or the NES, traced across its banks.
//!
//! A [`Mapping`] cuts the ROM into the pieces the cartridge places in the
//! address space: 32K at `$8000` of each bank (LoROM) or 64K banks from
//! `$C0` (HiROM). Each piece is disassembled as an image of its own, at
//! the address of its first byte, so each source assembles back to its
//! piece; in order the pieces are the ROM. Tracing runs across all of
//! them, through the mirrors the mapping has: a call into another bank
//! continues there, with the register widths of the caller.
//!
//! Addresses given to a [`Rom`] for labels and data are those the pieces
//! are disassembled at ([`Rom::origins`]); entries and tables may use any
//! address the mapping places the ROM at.
//!
//! The PRG of an NES cartridge ([`Rom::nes`]) is cut into the banks its
//! [`Board`] switches. The 6502 sees 64K only, so the bank byte of an
//! address names the piece instead; see [`Rom::nes`].

use std::collections::{HashMap, HashSet};

use mos65xx_core::Cpu;
use mos65xx_core::opcodes::Widths;

use crate::disassembler::{
    Banking, DisassembledLine, Disassembler, Error, Findings, Hints, MAX_NAMES, Segment, Warning,
    trace, vector_targets,
};
use crate::nes::{Board, Switch};

/// The largest ROM: what both mappings place without extension chips.
pub const MAX_ROM_BYTES: usize = 4 << 20;

/// How a cartridge places its ROM in the address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapping {
    /// 32K pieces at `$8000`–`$FFFF` of banks `$00`–`$7D`, then `$FE` and
    /// `$FF`; banks `$80`–`$FF` mirror `$00`–`$7F`.
    LoRom,
    /// 64K pieces in banks `$C0`–`$FF`, mirrored in `$40`–`$7D` and in
    /// the upper halves of `$00`–`$3F` and `$80`–`$BF`.
    HiRom,
}

impl Mapping {
    fn piece_size(self) -> usize {
        match self {
            Mapping::LoRom => 0x8000,
            Mapping::HiRom => 0x1_0000,
        }
    }

    /// The address of the first byte of piece `index`.
    fn origin(self, index: usize) -> u32 {
        let index = index as u32;
        match self {
            // Banks $7E and $7F are work RAM; their pieces sit in the
            // mirrors.
            Mapping::LoRom if index >= 0x7E => (index | 0x80) << 16 | 0x8000,
            Mapping::LoRom => index << 16 | 0x8000,
            Mapping::HiRom => (0xC0 + index) << 16,
        }
    }

    /// The piece and offset the mapping places at `addr`, if any. Whether
    /// the ROM is that large is for the caller to check.
    fn place(self, addr: u32) -> Option<(usize, usize)> {
        let (bank, low) = ((addr >> 16) as usize, (addr & 0xFFFF) as usize);
        if bank & 0xFE == 0x7E {
            return None;
        }
        match self {
            Mapping::LoRom => (low >= 0x8000).then(|| (bank & 0x7F, low - 0x8000)),
            Mapping::HiRom => match bank {
                0xC0.. => Some((bank - 0xC0, low)),
                0x40..=0x7D => Some((bank - 0x40, low)),
                _ => (low >= 0x8000).then_some((bank & 0x3F, low)),
            },
        }
    }
}

impl Mapping {
    /// The mapping the internal header of `rom` (without a copier
    /// header) names, if the header tells: the checksum and its
    /// complement, the map mode, the size, the title and a reset vector
    /// into the ROM area count for each candidate, and one has to win
    /// with a minimum score. A header that a ROM hack left with a stale checksum
    /// still counts through the rest. Where only one candidate can be a
    /// header at all, it needs a lower score of its own.
    pub fn detect(rom: &[u8]) -> Option<Mapping> {
        match (
            header_score(rom, Mapping::LoRom),
            header_score(rom, Mapping::HiRom),
        ) {
            (Some(lo), None) if lo >= MIN_SOLE_SCORE => Some(Mapping::LoRom),
            (None, Some(hi)) if hi >= MIN_SOLE_SCORE => Some(Mapping::HiRom),
            (Some(lo), Some(hi)) if lo >= MIN_SCORE && lo > hi => Some(Mapping::LoRom),
            (Some(lo), Some(hi)) if hi >= MIN_SCORE && hi > lo => Some(Mapping::HiRom),
            _ => None,
        }
    }
}

/// The least score a header needs: a matching map mode and one more
/// sign, or the checksum pair.
const MIN_SCORE: u32 = 3;
/// The least score of the only candidate that can be a header: a
/// matching map mode, the checksum pair, or the size and the title.
/// Arbitrary data scores less nearly always.
const MIN_SOLE_SCORE: u32 = 2;

/// How well the bytes where `mapping` keeps its header look like one;
/// none where it cannot be one at all.
fn header_score(rom: &[u8], mapping: Mapping) -> Option<u32> {
    let base = mapping.piece_size() - 0x40;
    let h = rom.get(base..base + 0x40)?;
    let word = |at: usize| u16::from_le_bytes([h[at], h[at + 1]]);
    // The CPU starts in bank zero, where both mappings put the ROM at
    // $8000 and above.
    if word(0x3C) < 0x8000 {
        return None;
    }
    let mut score = 0;
    let map_mode = h[0x15] & 0xEF;
    if map_mode == 0x20 | u8::from(mapping == Mapping::HiRom) {
        score += 2;
    }
    let (complement, checksum) = (word(0x1C), word(0x1E));
    if complement ^ checksum == 0xFFFF {
        score += 2;
        if checksum_of(rom) == Some(checksum) {
            score += 4;
        }
    }
    // The size byte is log2 of the size in KiB.
    if h[0x17] < 16
        && (0x400usize << h[0x17]).div_ceil(2) < rom.len()
        && rom.len() <= 0x400 << h[0x17]
    {
        score += 1;
    }
    // ASCII, or the katakana of JIS X 0201.
    if h[..0x15]
        .iter()
        .all(|&b| (0x20..0x7F).contains(&b) || (0xA1..0xE0).contains(&b))
    {
        score += 1;
    }
    Some(score)
}

/// The checksum the header keeps: the sum of all bytes, with a part past
/// a power of two counted as often as it fits that power. None for a
/// size where that does not come out even.
fn checksum_of(rom: &[u8]) -> Option<u16> {
    let sum = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0u16, |s, &b| s.wrapping_add(u16::from(b)))
    };
    let whole = 1usize << rom.len().ilog2();
    let rest = rom.len() - whole;
    if rest == 0 {
        return Some(sum(rom));
    }
    if !whole.is_multiple_of(rest) {
        return None;
    }
    let times = (whole / rest) as u16;
    Some(sum(&rom[..whole]).wrapping_add(sum(&rom[whole..]).wrapping_mul(times)))
}

/// Whether an 8K bank that can be switched in at `$8000` or `$A000` is
/// written for `$A000`: more of its `JSR` and `JMP` go there than to
/// `$8000`–`$9FFF`.
// Simplification: counts byte patterns, code or not; a bank with as many
// of each, or none, is taken for `$8000`.
fn upper_half(bank: &[u8]) -> bool {
    let (mut low, mut high) = (0, 0);
    for w in bank.windows(3).filter(|w| matches!(w[0], 0x20 | 0x4C)) {
        match w[2] {
            0x80..=0x9F => low += 1,
            0xA0..=0xBF => high += 1,
            _ => {}
        }
    }
    high > low
}

/// Where the PRG bank of an NES ROM is seen in `$8000`–`$FFFF`.
#[derive(Debug, Clone, Copy)]
struct Window {
    /// The first address it covers and the one after its last; a bank
    /// smaller than that is mirrored across it.
    start: u32,
    end: u32,
    /// Whether it stays there; otherwise it is one of several banks that
    /// can be switched in.
    fixed: bool,
}

/// How the pieces of a ROM are placed.
enum Map {
    Snes(Mapping),
    /// One window per piece. Addresses carry the index of a piece in
    /// their bank byte: code of piece 3 runs at `$03xxxx`, so it reaches
    /// its own bank and the fixed ones, but not another switched one.
    Nes(Vec<Window>),
}

/// A ROM cut into its pieces, disassembled together.
pub struct Rom {
    map: Map,
    cpu: Cpu,
    pieces: Vec<Disassembler>,
    entries: Vec<(u32, Widths)>,
    traced: bool,
    hints: Hints,
    /// Every name given, at its address with the bank byte of its piece:
    /// one name stands for one address across all pieces.
    names: HashMap<String, u32>,
}

impl Rom {
    /// The ROM `data`, without a copier header, placed by `mapping`. The
    /// last piece may be short.
    pub fn new(data: &[u8], mapping: Mapping) -> Result<Self, Error> {
        if data.is_empty() || data.len() > MAX_ROM_BYTES {
            return Err(Error::RomSize(data.len()));
        }
        let pieces = data
            .chunks(mapping.piece_size())
            .enumerate()
            .map(|(i, piece)| Disassembler::new(piece.to_vec(), mapping.origin(i), Cpu::M65816))
            .collect::<Result<_, _>>()?;
        Ok(Rom {
            map: Map::Snes(mapping),
            cpu: Cpu::M65816,
            pieces,
            entries: Vec::new(),
            traced: false,
            hints: Hints::default(),
            names: HashMap::new(),
        })
    }

    /// The PRG `prg` of an NES cartridge with `board`, decoded at the
    /// level `cpu`, one piece per bank. Each piece is disassembled at the
    /// address the board shows it at, and addressed with its index as the
    /// bank byte: the second bank of a UxROM at `$018000`, its fixed bank
    /// at `$07C000`. An address without a bank byte is one of the first
    /// piece or of a fixed one.
    ///
    /// A path from a fixed bank into a switched window ends there, unless
    /// tracing follows the writes that switch banks; see
    /// [`Rom::switch_banks`].
    pub fn nes(prg: &[u8], board: Board, cpu: Cpu) -> Result<Self, Error> {
        if prg.is_empty() || prg.len() > MAX_ROM_BYTES {
            return Err(Error::RomSize(prg.len()));
        }
        let window = |start, end, fixed| Window { start, end, fixed };
        // With 32K at most there is nothing to switch: the one bank that
        // could be switched in sits at $8000 (some MMC1 games reset there).
        let board = match board {
            Board::Whole32 | Board::Last16 | Board::Halves16 if prg.len() <= 0x8000 => Board::Fixed,
            board => board,
        };
        let len = prg.len();
        // The bank byte numbers the banks, so there are 256 at most.
        let fits = match board {
            Board::Fixed => matches!(len, 0x2000 | 0x4000 | 0x8000),
            Board::Last16 | Board::Halves16 => len.is_multiple_of(0x4000) && len <= 0x100 * 0x4000,
            Board::Last8 => len.is_multiple_of(0x2000) && (0x4000..=0x100 * 0x2000).contains(&len),
            Board::Whole32 => len.is_multiple_of(0x8000) && len <= 0x100 * 0x8000,
        };
        if !fits {
            return Err(Error::BadHeader(
                "the PRG size does not fit the banks of the board, or makes more than 256",
            ));
        }
        let (size, windows): (usize, Vec<Window>) = match board {
            Board::Fixed => (len, vec![window(0x8000, 0x1_0000, true)]),
            Board::Last16 | Board::Halves16 => {
                let banks = len / 0x4000;
                let fixed = |i| i == banks - 1 || (board == Board::Halves16 && i % 16 == 15);
                let w = (0..banks)
                    .map(|i| match fixed(i) {
                        true => window(0xC000, 0x1_0000, true),
                        false => window(0x8000, 0xC000, false),
                    })
                    .collect();
                (0x4000, w)
            }
            Board::Last8 => {
                let mut w: Vec<Window> = prg
                    .chunks(0x2000)
                    .take(prg.len() / 0x2000 - 2)
                    .map(|bank| {
                        let start = if upper_half(bank) { 0xA000 } else { 0x8000 };
                        window(start, start + 0x2000, false)
                    })
                    .collect();
                w.push(window(0xC000, 0xE000, true));
                w.push(window(0xE000, 0x1_0000, true));
                (0x2000, w)
            }
            Board::Whole32 => (0x8000, vec![window(0x8000, 0x1_0000, false); len / 0x8000]),
        };
        // Each piece ends where its window does; a smaller one is
        // mirrored below.
        let pieces = prg
            .chunks(size)
            .zip(&windows)
            .map(|(bank, w)| Disassembler::new(bank.to_vec(), w.end - size as u32, cpu))
            .collect::<Result<_, _>>()?;
        Ok(Rom {
            map: Map::Nes(windows),
            cpu,
            pieces,
            entries: Vec::new(),
            traced: false,
            hints: Hints::default(),
            names: HashMap::new(),
        })
    }

    /// Follow the bank switches of `switch` while tracing an NES ROM: a
    /// path that writes a known bank number goes on in that bank, one
    /// that writes an unknown one reaches only the fixed banks from there
    /// (or keeps its bank, on a board without any). A call goes on in
    /// the bank its routine selects, if a few instructions from its start
    /// tell. Constants loaded into the registers, and the last one stored
    /// to RAM, are followed for this. MMC3 has two switched windows, and
    /// a path knows the bank of each.
    ///
    /// The path that reaches an instruction first decides its bank, as it
    /// decides everything else; a routine in a fixed bank that calls into
    /// the switched one does so in the bank of its first caller. No effect
    /// on an SNES ROM.
    pub fn switch_banks(&mut self, switch: Switch) {
        if let Map::Nes(windows) = &self.map {
            let fixed = windows.iter().any(|w| w.fixed);
            self.hints.banking = Some(Banking {
                switch,
                banks: windows.len() as u32,
                unknown: fixed.then(|| windows.len() as u32 - 1),
                halves: windows.len() > 16 && windows[15].fixed,
            });
        }
    }

    /// The bank byte the addresses of piece `index` carry beyond those it
    /// is disassembled at.
    fn base(&self, index: usize) -> u32 {
        match self.map {
            Map::Snes(_) => 0,
            Map::Nes(_) => (index as u32) << 16,
        }
    }

    /// The address each piece is disassembled at, with its bank byte, in
    /// the order of the ROM.
    pub fn origins(&self) -> Vec<u32> {
        (0..self.pieces.len())
            .map(|i| self.base(i) | self.pieces[i].origin())
            .collect()
    }

    /// The piece and offset that hold `addr`.
    fn locate(&self, addr: u32) -> Option<(usize, usize)> {
        let (index, off) = match &self.map {
            Map::Snes(mapping) => mapping.place(addr)?,
            Map::Nes(windows) => {
                let (index, low) = ((addr >> 16) as usize, addr & 0xFFFF);
                // A bank byte past the last bank names no bank.
                if index >= windows.len() {
                    return None;
                }
                let covers = |w: &Window| (w.start..w.end).contains(&low);
                // Of several fixed banks, the first from this one on: the
                // one of its half on MMC1 with two halves.
                let mut fixed =
                    (0..windows.len()).filter(|&i| windows[i].fixed && covers(&windows[i]));
                let index = if covers(&windows[index]) {
                    index
                } else {
                    fixed
                        .clone()
                        .find(|&i| i >= index)
                        .or_else(|| fixed.next())?
                };
                let size = self.pieces[index].data().len() as u32;
                (index, ((low - windows[index].start) % size) as usize)
            }
        };
        (off < self.pieces.get(index)?.data().len()).then_some((index, off))
    }

    /// `addr` as a path starts there, if a piece holds it: on the NES,
    /// an address of a fixed bank without a bank byte gets the one of
    /// that bank, so that its jumps into a switched window end instead
    /// of assuming the first bank switched in. With a bank byte, code in
    /// a fixed bank runs with that bank switched in.
    fn pinned(&self, addr: u32) -> Option<u32> {
        let (index, _) = self.locate(addr)?;
        Some(match self.map {
            Map::Nes(_) if addr >> 16 == 0 => self.base(index) | addr,
            _ => addr,
        })
    }

    fn read(&self, addr: u32) -> Option<u8> {
        self.locate(addr).map(|(i, off)| self.pieces[i].data()[off])
    }

    /// The piece that holds `addr`, any address the mapping places there
    /// (a mirror bank on the SNES among them), and the address there it
    /// is disassembled at.
    fn piece_of(&self, addr: u32) -> Option<(usize, u32)> {
        self.locate(addr)
            .map(|(i, off)| (i, self.pieces[i].origin() + off as u32))
    }

    /// Name an address of a piece, as [`Disassembler::add_label`] does. A
    /// name for an address outside the pieces is not needed for any
    /// line and is dropped.
    pub fn add_label(&mut self, addr: u32, name: &str) -> Result<(), Error> {
        match self.piece_of(addr) {
            Some((i, at)) => {
                let key = self.base(i) | at;
                if self.names.get(name).is_some_and(|&other| other != key) {
                    return Err(Error::DuplicateName(name.to_string()));
                }
                let old = self.pieces[i].label_at(at).map(str::to_string);
                if old.is_none() && self.names.len() == MAX_NAMES {
                    return Err(Error::TooManyNames);
                }
                self.pieces[i].add_label(at, name)?;
                if let Some(old) = old {
                    self.names.remove(&old);
                }
                self.names.insert(name.to_string(), key);
                Ok(())
            }
            None if addr > 0xFF_FFFF => Err(Error::NoSuchAddress {
                address: addr,
                cpu: self.cpu,
            }),
            None => Ok(()),
        }
    }

    /// Mark `start..=end` as data, any addresses the mapping places in
    /// the ROM. On the NES both ends have to lie in the same piece, or
    /// outside all; on the SNES a range across pieces is marked in the
    /// addresses they are disassembled at.
    pub fn add_data(&mut self, start: u32, end: u32) -> Result<(), Error> {
        if let Map::Snes(_) = self.map
            && !matches!(
                (self.piece_of(start), self.piece_of(end)),
                (Some((i, _)), Some((j, _))) if i == j
            )
        {
            for piece in &mut self.pieces {
                piece.add_data(start, end)?;
            }
            return Ok(());
        }
        if start > end {
            return Err(Error::EmptyRange { start, end });
        }
        match (self.piece_of(start), self.piece_of(end)) {
            (None, None) if end <= 0xFF_FFFF => Ok(()),
            (Some((i, from)), Some((j, to))) if i == j && from <= to => {
                self.pieces[i].add_data(from, to)
            }
            _ => Err(Error::SplitRange { start, end }),
        }
    }

    /// Trace from `addr`, which the mapping has to place in the ROM, with
    /// the register `widths` there.
    pub fn add_entry(&mut self, addr: u32, widths: Widths) -> Result<(), Error> {
        let Some(addr) = self.pinned(addr) else {
            return Err(Error::OutsideImage(addr));
        };
        self.traced = true;
        self.entries.push((addr, widths));
        Ok(())
    }

    /// Mark `start..=end` as a table of code pointers, as
    /// [`Disassembler::add_table`] does. A two-byte pointer is an address
    /// in the bank of `start`. The range is marked as data in the
    /// addresses of the pieces.
    pub fn add_table(
        &mut self,
        start: u32,
        end: u32,
        long: bool,
        widths: Widths,
    ) -> Result<usize, Error> {
        self.add_data(start, end)?;
        self.traced = true;
        let size: u32 = if long { 3 } else { 2 };
        let mut added = 0;
        let mut at = start;
        // The range is at most 16M; a pointer it does not hold in full,
        // or one into no piece, is skipped.
        while u64::from(at) + u64::from(size) - 1 <= u64::from(end) {
            let bytes: Option<Vec<u8>> = (at..at + size).map(|a| self.read(a)).collect();
            if let Some(bytes) = bytes {
                let value = bytes
                    .iter()
                    .rev()
                    .fold(0, |value, byte| value << 8 | u32::from(*byte));
                let target = if long { value } else { start & !0xFFFF | value };
                if let Some(target) = self.pinned(target) {
                    self.entries.push((target, widths));
                    added += 1;
                }
            }
            at += size;
        }
        Ok(added)
    }

    /// Switch to tracing and add the interrupt vectors of bank zero as
    /// entries with 8-bit registers, as [`Disassembler::trace_vectors`]
    /// does. Returns the addresses added.
    /// On the NES, the vectors of every piece in whose window they lie:
    /// the fixed bank, or each bank of a board without one.
    pub fn trace_vectors(&mut self) -> Vec<u32> {
        self.traced = true;
        let added: Vec<u32> = match &self.map {
            Map::Snes(_) => vector_targets(self.cpu, |addr| self.read(addr)),
            Map::Nes(windows) => (0..windows.len())
                .filter(|&i| (windows[i].start..windows[i].end).contains(&0xFFFA))
                .flat_map(|i| {
                    let base = self.base(i);
                    vector_targets(self.cpu, |addr| self.read(base | addr))
                        .into_iter()
                        .map(move |target| base | target)
                })
                .collect(),
        };
        self.entries
            .extend(added.iter().map(|&target| (target, Widths::default())));
        added
    }

    /// Follow the tables tracing finds, as [`Disassembler::find_tables`]
    /// does, across the pieces.
    pub fn find_tables(&mut self) {
        self.traced = true;
        self.hints.tables = true;
    }

    /// Read calls to the routine at `addr`, any address the mapping
    /// places in the ROM, as followed by a table, as
    /// [`Disassembler::add_dispatch`] does.
    pub fn add_dispatch(&mut self, addr: u32, long: bool) -> Result<(), Error> {
        if self.locate(addr).is_none() {
            return Err(Error::OutsideImage(addr));
        }
        self.traced = true;
        self.hints.dispatchers.push((addr, long));
        Ok(())
    }

    /// The warnings, tables and dispatchers tracing found across the
    /// pieces, as [`Disassembler::findings`] gives them.
    pub fn findings(&self) -> Findings {
        let mut found = Findings::default();
        for layout in self.layouts().into_iter().flatten() {
            found.warnings.extend(layout.warnings);
            found.tables.extend(layout.tables);
            found.dispatchers.extend(layout.dispatchers);
        }
        found.warnings.sort_by_key(Warning::address);
        found
    }

    fn layouts(&self) -> Option<Vec<crate::disassembler::Layout>> {
        if !self.traced {
            return None;
        }
        let segments: Vec<Segment> = self
            .pieces
            .iter()
            .enumerate()
            .map(|(i, p)| Segment {
                data: p.data(),
                origin: self.base(i) | p.origin(),
                marked: p.marked(),
            })
            .collect();
        let mut layouts = trace(self.cpu, &segments, &self.entries, &self.hints, |addr| {
            self.locate(addr)
        });
        // Warnings and tables keep the bank byte; the names a piece
        // defines are in the addresses it is disassembled at.
        for layout in &mut layouts {
            for target in &mut layout.targets {
                *target &= self.cpu.max_address();
            }
        }
        Some(layouts)
    }

    /// What tracing found questionable, ordered by address. Empty
    /// without tracing.
    pub fn warnings(&self) -> Vec<Warning> {
        self.findings().warnings
    }

    /// The lines of every piece, in the order of the ROM, at addresses
    /// with the bank byte of the piece.
    pub fn disassemble(&self) -> Vec<DisassembledLine> {
        let mut layouts = self.layouts().map(Vec::into_iter);
        let mut lines = Vec::new();
        for (i, piece) in self.pieces.iter().enumerate() {
            let start = lines.len();
            match layouts.as_mut().and_then(Iterator::next) {
                Some(layout) => lines.extend(piece.disassemble_with(layout)),
                None => lines.extend(piece.disassemble()),
            }
            for line in &mut lines[start..] {
                line.address |= self.base(i);
            }
        }
        lines
    }

    /// The names given whose address carries no line of `lines`, at
    /// addresses with the bank byte of their piece.
    pub fn unplaced_labels(&self, lines: &[DisassembledLine]) -> Vec<(u32, &str)> {
        let placed: HashSet<u32> = lines.iter().map(|line| line.address).collect();
        let mut names: Vec<(u32, &str)> = self
            .pieces
            .iter()
            .enumerate()
            .flat_map(|(i, piece)| {
                let base = self.base(i);
                piece
                    .unplaced_labels(&[])
                    .into_iter()
                    .map(move |(addr, name)| (base | addr, name))
            })
            .filter(|(addr, _)| !placed.contains(addr))
            .collect();
        names.sort_unstable();
        names
    }

    /// The source of every piece, in the order of the ROM. Each assembles
    /// back to its piece.
    pub fn sources(&self) -> Vec<String> {
        match self.layouts() {
            Some(layouts) => self
                .pieces
                .iter()
                .zip(layouts)
                .map(|(piece, layout)| piece.source_with(layout))
                .collect(),
            None => self.pieces.iter().map(Disassembler::source).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mappings_place_the_pieces() {
        let lo = Mapping::LoRom;
        assert_eq!(lo.origin(0), 0x00_8000);
        assert_eq!(lo.origin(0x7E), 0xFE_8000);
        assert_eq!(lo.place(0x00_FFFC), Some((0, 0x7FFC)));
        assert_eq!(lo.place(0x81_8000), Some((1, 0)));
        assert_eq!(lo.place(0xFE_8001), Some((0x7E, 1)));
        assert_eq!(lo.place(0x01_7FFF), None);
        assert_eq!(lo.place(0x7E_8000), None);
        let hi = Mapping::HiRom;
        assert_eq!(hi.origin(1), 0xC1_0000);
        assert_eq!(hi.place(0x00_FFFC), Some((0, 0xFFFC)));
        assert_eq!(hi.place(0x00_1234), None);
        assert_eq!(hi.place(0x41_1234), Some((1, 0x1234)));
        assert_eq!(hi.place(0x81_8000), Some((1, 0x8000)));
        assert_eq!(hi.place(0xC1_0000), Some((1, 0)));
        assert_eq!(hi.place(0x7F_0000), None);
    }

    #[test]
    fn tracing_crosses_banks() {
        // LoROM, two pieces. Reset at $00:8000: REP #$20; JSL $81:8000;
        // RTS. At $01:8000 (through its mirror): LDA #$1234 with the
        // widths of the caller; RTL; then a byte no path reaches.
        let mut rom = vec![0u8; 0x8000 + 8];
        rom[..7].copy_from_slice(&[0xC2, 0x20, 0x22, 0x00, 0x80, 0x81, 0x60]);
        rom[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        rom[0x8000..0x8005].copy_from_slice(&[0xA9, 0x34, 0x12, 0x6B, 0xEA]);
        let mut r = Rom::new(&rom, Mapping::LoRom).unwrap();
        assert_eq!(r.origins(), [0x00_8000, 0x01_8000]);
        assert_eq!(r.trace_vectors(), [0x8000]);
        assert!(r.warnings().is_empty());
        let sources = r.sources();
        assert!(
            sources[0].starts_with(
                ".org $8000\nL8000:\n        rep #$20\n        .a16\n        jsl $818000\n        rts\n"
            ),
            "{}",
            sources[0]
        );
        assert_eq!(
            sources[1],
            ".org $018000\n        .a16\nL018000:\n        lda #$1234\n        rtl\n        .byte $ea,$00,$00,$00\n"
        );
        // Labels and data go to the piece that holds them, also when given
        // in a mirror bank.
        r.add_label(0x81_8004, "spare").unwrap();
        r.add_label(0x7E_0000, "ram").unwrap();
        r.add_data(0x81_8003, 0x81_8003).unwrap();
        assert!(r.sources()[1].contains("spare:\n"));
        assert_eq!(r.warnings().len(), 1);
    }

    /// A ROM of `len` bytes with a valid header for `mapping`.
    fn with_header(len: usize, mapping: Mapping) -> Vec<u8> {
        let mut rom = vec![0u8; len];
        let h = mapping.piece_size() - 0x40;
        rom[h..h + 0x15].copy_from_slice(b"TEST TITLE           ");
        rom[h + 0x15] = 0x20 | u8::from(mapping == Mapping::HiRom);
        rom[h + 0x17] = (len >> 10).ilog2() as u8;
        rom[h + 0x3C..h + 0x3E].copy_from_slice(&[0x00, 0x80]);
        // The two words sum to $1FE whatever they are.
        rom[h + 0x1C..h + 0x1E].copy_from_slice(&[0xFF, 0xFF]);
        let sum = checksum_of(&rom).unwrap();
        rom[h + 0x1C..h + 0x1E].copy_from_slice(&(!sum).to_le_bytes());
        rom[h + 0x1E..h + 0x20].copy_from_slice(&sum.to_le_bytes());
        rom
    }

    #[test]
    fn the_header_tells_the_mapping() {
        let lo = with_header(0x2_0000, Mapping::LoRom);
        assert_eq!(Mapping::detect(&lo), Some(Mapping::LoRom));
        let hi = with_header(0x2_0000, Mapping::HiRom);
        assert_eq!(Mapping::detect(&hi), Some(Mapping::HiRom));
        // A stale checksum: the map mode, size and title still tell.
        let mut hack = hi.clone();
        hack[0x1_0000] ^= 1;
        assert_eq!(Mapping::detect(&hack), Some(Mapping::HiRom));
        // No header, a reset vector into RAM, or too small for either.
        assert_eq!(Mapping::detect(&[0; 0x2_0000]), None);
        let mut ram = lo.clone();
        ram[0x7FFD] = 0x12;
        assert_eq!(Mapping::detect(&ram), None);
        // Only one place has a reset vector: that alone, which arbitrary
        // data has as often as not, is no header; with its map mode too,
        // it is.
        let mut bare = vec![0; 0x2_0000];
        bare[0x7FFD] = 0x80;
        assert_eq!(Mapping::detect(&bare), None);
        bare[0x7FD5] = 0x20;
        assert_eq!(Mapping::detect(&bare), Some(Mapping::LoRom));
        assert_eq!(Mapping::detect(&[0; 0x100]), None);
        // Two headers, each with all but the checksum right: no guess.
        let mut both = lo.clone();
        both[0x8000..].copy_from_slice(&hi[0x8000..]);
        assert_eq!(Mapping::detect(&both), None);
    }

    #[test]
    fn checksums_mirror_the_rest() {
        // 96K: the last 32K count twice.
        let mut rom = vec![1u8; 0x1_8000];
        rom[0x1_0000..].fill(2);
        assert_eq!(checksum_of(&rom), Some((0x1_0000 + 2 * 2 * 0x8000) as u16));
        assert_eq!(checksum_of(&[1; 0x1_8001]), None);
    }

    #[test]
    fn nes_banks_reach_their_own_and_the_fixed_ones() {
        // UxROM of three 16K banks. Bank 0 at $8000: JSR $C003; RTS. The
        // fixed bank at $C000: JMP $8000 (which bank is switched in is not
        // known); RTS. Reset at $C000.
        let mut prg = vec![0u8; 0xC000];
        prg[..4].copy_from_slice(&[0x20, 0x03, 0xC0, 0x60]);
        prg[0x8000..0x8004].copy_from_slice(&[0x4C, 0x00, 0x80, 0x60]);
        prg[0xBFFC..0xBFFE].copy_from_slice(&[0x00, 0xC0]);
        let mut r = Rom::nes(&prg, Board::Last16, Cpu::M6502).unwrap();
        assert_eq!(r.origins(), [0x00_8000, 0x01_8000, 0x02_C000]);
        assert_eq!(r.locate(0x00_C003), Some((2, 3)));
        assert_eq!(r.locate(0x01_8001), Some((1, 1)));
        assert_eq!(r.locate(0x02_8000), None);
        assert_eq!(r.locate(0x05_8000), None);
        assert_eq!(r.trace_vectors(), [0x02_C000]);
        let lines = r.disassemble();
        assert_eq!(lines[0].text, ".byte $20,$03,$c0,$60,$00,$00,$00,$00");
        assert_eq!(lines[0].address, 0x00_8000);
        // Bank 0 is reached once it is named as an entry; its call goes
        // to the fixed bank, whose names its source cannot use (each bank
        // assembles alone).
        r.add_entry(0x00_8000, Widths::default()).unwrap();
        r.add_label(0x00_C003, "done").unwrap();
        let sources = r.sources();
        assert!(sources[0].starts_with(".org $8000\nL8000:\n        jsr $c003\n        rts\n"));
        assert!(sources[2].starts_with(".org $c000\nLc000:\n        jmp $8000\ndone:\n"));
        let lines = r.disassemble();
        assert!(
            lines
                .iter()
                .any(|l| l.address == 0x02_C003 && l.text == "rts")
        );
        assert!(r.warnings().is_empty());
        // Data ranges stay within one bank.
        assert_eq!(r.add_data(0x02_C010, 0x02_C01F), Ok(()));
        assert_eq!(
            r.add_data(0x00_BFFF, 0x02_C000),
            Err(Error::SplitRange {
                start: 0x00_BFFF,
                end: 0x02_C000
            })
        );
    }

    #[test]
    fn tracing_follows_bank_switches() {
        // UxROM of four 16K banks, the last fixed at $C000, where reset
        // switches to bank 1 with a store and to bank 2 through a routine,
        // calling $8000 after each. A bank number counted down in a loop
        // is not known past it: the call to $8010 then ends.
        let mut prg = vec![0u8; 0x1_0000];
        #[rustfmt::skip]
        let reset = [
            0xA9, 0x01, 0x8D, 0x00, 0x80, 0x20, 0x00, 0x80, // lda #1; sta $8000; jsr $8000
            0xA9, 0x02, 0x20, 0x30, 0xC0, 0x20, 0x00, 0x80, // lda #2; jsr $c030; jsr $8000
            0xA2, 0x03, 0xCA, 0xD0, 0xFD, 0x8E, 0x00, 0x80, // ldx #3; dex; bne; stx $8000
            0x20, 0x10, 0x80, 0x4C, 0x1B, 0xC0,             // jsr $8010; jmp *
        ];
        prg[0xC000..0xC000 + reset.len()].copy_from_slice(&reset);
        prg[0xC030..0xC034].copy_from_slice(&[0x8D, 0xF0, 0xFF, 0x60]); // sta $fff0; rts
        prg[0x4000] = 0x60; // bank 1: rts
        prg[0x8000..0x8002].copy_from_slice(&[0xEA, 0x60]); // bank 2: nop; rts
        for bank in 0..3 {
            prg[bank * 0x4000 + 0x10] = 0x60;
        }
        prg[0xFFFC..0xFFFE].copy_from_slice(&[0x00, 0xC0]);
        let code = |r: &Rom| -> Vec<(u32, String)> {
            r.disassemble()
                .into_iter()
                .filter(|l| l.address < 0x03_0000 && !l.text.starts_with('.'))
                .map(|l| (l.address, l.text))
                .collect()
        };
        let mut r = Rom::nes(&prg, Board::Last16, Cpu::M6502).unwrap();
        r.trace_vectors();
        assert!(code(&r).is_empty());
        r.switch_banks(Switch::of_mapper(2).unwrap());
        let reached = [(0x01_8000, "rts"), (0x02_8000, "nop"), (0x02_8001, "rts")];
        assert_eq!(code(&r), reached.map(|(a, t)| (a, t.to_string())));
        assert!(r.warnings().is_empty());

        // MMC3 of four 8K banks, bank 1 written for $A000. Reset sets
        // bank 0 at $8000, then bank 1 at $A000 with a number that goes
        // through RAM; each window keeps its own bank.
        let mut prg = vec![0u8; 0x8000];
        #[rustfmt::skip]
        let reset = [
            0xA9, 0x06, 0x8D, 0x00, 0x80, 0xA9, 0x00, 0x8D, 0x01, 0x80, // R6 = 0
            0xA9, 0x07, 0x8D, 0x00, 0x80, 0xA9, 0x01, 0x85, 0x10,       // lda #1; sta $10
            0xA9, 0xFF, 0xA5, 0x10, 0x8D, 0x01, 0x80,                   // lda $10: R7 = 1
            0x20, 0x00, 0x80, 0x4C, 0x00, 0xA0,                         // jsr $8000; jmp $a000
        ];
        prg[0x6000..0x6000 + reset.len()].copy_from_slice(&reset);
        prg[0] = 0x60; // bank 0: rts
        prg[0x2000..0x2003].copy_from_slice(&[0x4C, 0x00, 0xA0]); // bank 1: jmp $a000
        prg[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0xE0]);
        let mut r = Rom::nes(&prg, Board::Last8, Cpu::M6502).unwrap();
        r.switch_banks(Switch::of_mapper(4).unwrap());
        r.trace_vectors();
        let reached = [(0x00_8000, "rts"), (0x01_A000, "jmp $a000")];
        assert_eq!(code(&r), reached.map(|(a, t)| (a, t.to_string())));
        assert!(r.warnings().is_empty());
    }

    #[test]
    fn tracing_ends_where_the_bank_is_unsure() {
        // Code in the switched banks below `$03_0000` / `$06_0000`.
        let switched = |r: &Rom, below: u32| -> Vec<u32> {
            r.disassemble()
                .into_iter()
                .filter(|l| l.address < below && !l.text.starts_with('.'))
                .map(|l| l.address)
                .collect()
        };
        let uxrom = |code: &[u8], at: usize| {
            let mut prg = vec![0u8; 0x1_0000];
            prg[at..at + code.len()].copy_from_slice(code);
            for bank in 0..3 {
                prg[bank * 0x4000..bank * 0x4000 + 2].copy_from_slice(&[0xEA, 0x60]);
            }
            prg[0xFFFC..0xFFFE].copy_from_slice(&[0x00, 0xC0]);
            let mut r = Rom::nes(&prg, Board::Last16, Cpu::M6502).unwrap();
            r.switch_banks(Switch::of_mapper(2).unwrap());
            r
        };
        // A branch target has the values past the branch: X counts up in
        // the loop, so the bank stored at `sel` is unknown.
        #[rustfmt::skip]
        let looped = [
            0xA2, 0x01, 0xE0, 0x02, 0xF0, 0x04, // ldx #1; loop: cpx #2; beq sel
            0xE8, 0x4C, 0x02, 0xC0,             // inx; jmp loop
            0x8E, 0x00, 0x80, 0x4C, 0x00, 0x80, // sel: stx $8000; jmp $8000
        ];
        let mut r = uxrom(&looped, 0xC000);
        r.trace_vectors();
        assert!(switched(&r, 0x03_0000).is_empty());
        // A store through an unknown index reaches the bank register with
        // some indexes and RAM with the others: the bank stored is known.
        #[rustfmt::skip]
        let indexed = [
            0xA9, 0x01, 0x8D, 0x00, 0x80, 0xA6, 0x10, // lda #1; sta $8000; ldx $10
            0xA9, 0x02, 0x9D, 0xFF, 0x7F,             // lda #2; sta $7fff,x
            0x4C, 0x00, 0x80,                         // jmp $8000
        ];
        let mut r = uxrom(&indexed, 0xC000);
        r.trace_vectors();
        assert_eq!(switched(&r, 0x03_0000), [0x02_8000, 0x02_8001]);
        // A routine is followed both ways at a branch, as flags are not:
        // where the ways select different banks, the bank is unknown, and
        // where they select the same, it is that one.
        let call = |routine: &[u8]| {
            let mut code = vec![0x20, 0x10, 0xC0, 0x20, 0x00, 0x80, 0x4C, 0x06, 0xC0];
            code.resize(0x10, 0);
            code.extend(routine); // $c010
            code
        };
        #[rustfmt::skip]
        let either = [
            0xA9, 0x00, 0xF0, 0x02, 0xA9, 0x01, // lda #0; beq sel; lda #1
            0x8D, 0x00, 0x80, 0x60,             // sel: sta $8000; rts
        ];
        let mut r = uxrom(&call(&either), 0xC000);
        r.trace_vectors();
        assert!(switched(&r, 0x03_0000).is_empty());
        #[rustfmt::skip]
        let same = [
            0xA9, 0x02, 0xF0, 0x01, 0xEA,       // lda #2; beq sel; nop
            0x8D, 0x00, 0x80, 0x60,             // sel: sta $8000; rts
        ];
        let mut r = uxrom(&call(&same), 0xC000);
        r.trace_vectors();
        assert_eq!(switched(&r, 0x03_0000), [0x02_8000, 0x02_8001]);
        // A way that switches for a while and restores an unknown bank
        // leaves it to the other, which keeps bank 1 of the caller.
        #[rustfmt::skip]
        let restore = [
            0xA9, 0x01, 0x8D, 0x00, 0x80,       // lda #1; sta $8000
            0x20, 0x10, 0xC0, 0x20, 0x00, 0x80, // jsr $c010; jsr $8000
            0x4C, 0x0B, 0xC0, 0x00, 0x00,       // jmp *
            0xA5, 0x10, 0xF0, 0x0A,             // $c010: lda $10; beq done
            0xA9, 0x02, 0x8D, 0x00, 0x80,       // lda #2; sta $8000
            0xA5, 0x10, 0x8D, 0x00, 0x80,       // lda $10; sta $8000
            0x60,                               // done: rts
        ];
        let mut r = uxrom(&restore, 0xC000);
        r.trace_vectors();
        assert_eq!(switched(&r, 0x03_0000), [0x01_8000, 0x01_8001]);
        // An entry without a bank byte into the fixed bank does not assume
        // the first bank switched in.
        let mut r = uxrom(&[0x4C, 0x00, 0x80], 0xC100);
        r.add_entry(0xC100, Widths::default()).unwrap();
        assert!(switched(&r, 0x03_0000).is_empty());
        let mut r = uxrom(&[0x4C, 0x00, 0x80], 0xC100);
        r.add_entry(0x01_C100, Widths::default()).unwrap();
        assert_eq!(switched(&r, 0x03_0000), [0x01_8000, 0x01_8001]);
        // A bank byte past the last bank names nothing.
        assert!(r.add_entry(0x04_C100, Widths::default()).is_err());

        // MMC3: after R6 alone, a jump into the $A000 window, whose bank
        // is unknown, ends.
        let mut prg = vec![0u8; 0x1_0000];
        #[rustfmt::skip]
        let reset = [
            0xA9, 0x06, 0x8D, 0x00, 0x80, 0xA9, 0x01, 0x8D, 0x01, 0x80, // R6 = 1
            0x4C, 0x00, 0xA0,                                           // jmp $a000
        ];
        prg[0xE000..0xE000 + reset.len()].copy_from_slice(&reset);
        prg[0x2000..0x2004].copy_from_slice(&[0xEA, 0x4C, 0x00, 0xA0]);
        prg[0xFFFC..0xFFFE].copy_from_slice(&[0x00, 0xE0]);
        let mut r = Rom::nes(&prg, Board::Last8, Cpu::M6502).unwrap();
        r.switch_banks(Switch::of_mapper(4).unwrap());
        r.trace_vectors();
        assert!(switched(&r, 0x06_0000).is_empty());
    }

    #[test]
    fn surom_switches_both_halves() {
        // MMC1 of 512K: banks 15 and 31 fixed at $C000, one per half.
        // Reset in bank 31 selects bank $1E through a routine that writes
        // the low bits to $E000 and bit 4 to the first CHR register, with
        // a byte whose other bits come from RAM, then calls $8000.
        let mut prg = vec![0u8; 0x8_0000];
        #[rustfmt::skip]
        let reset = [
            0xA9, 0x1E, 0x20, 0x20, 0xC0, // lda #$1e; jsr $c020
            0x20, 0x00, 0x80, 0x4C, 0x08, 0xC0, // jsr $8000; jmp *
        ];
        let mut routine = vec![0x48, 0x29, 0x0F]; // pha; and #$0f
        for i in 0..5 {
            routine.extend([0x8D, 0x00, 0xE0]); // sta $e000
            routine.extend(if i < 4 { &[0x4A][..] } else { &[] }); // lsr
        }
        routine.extend([0x68, 0x29, 0x10, 0x05, 0x10]); // pla; and #$10; ora $10
        for i in 0..5 {
            routine.extend([0x8D, 0x00, 0xA0]); // sta $a000
            routine.extend(if i < 4 { &[0x4A][..] } else { &[] }); // lsr
        }
        routine.push(0x60);
        let fixed = 31 * 0x4000;
        prg[fixed..fixed + reset.len()].copy_from_slice(&reset);
        prg[fixed + 0x20..fixed + 0x20 + routine.len()].copy_from_slice(&routine);
        prg[fixed + 0x3FFC..fixed + 0x3FFE].copy_from_slice(&[0x00, 0xC0]);
        for bank in [14, 30] {
            prg[bank * 0x4000..bank * 0x4000 + 2].copy_from_slice(&[0xEA, 0x60]);
        }
        let mut r = Rom::nes(&prg, Board::Halves16, Cpu::M6502).unwrap();
        assert_eq!(r.origins()[14..17], [0x0E_8000, 0x0F_C000, 0x10_8000]);
        // A fixed address is in the fixed bank of the half.
        assert_eq!(r.locate(0xC001), Some((15, 1)));
        assert_eq!(r.locate(0x03_C001), Some((15, 1)));
        assert_eq!(r.locate(0x14_C001), Some((31, 1)));
        r.switch_banks(Switch::of_mapper(1).unwrap());
        r.trace_vectors();
        let switched: Vec<u32> = r
            .disassemble()
            .into_iter()
            .filter(|l| (l.address as u16) < 0xC000 && !l.text.starts_with('.'))
            .map(|l| l.address)
            .collect();
        assert_eq!(switched, [0x1E_8000, 0x1E_8001]);
    }

    #[test]
    fn nes_boards_place_their_banks() {
        // 16K that does not switch: mirrored at $8000 and $C000.
        let r = Rom::nes(&[0; 0x4000], Board::Fixed, Cpu::M6502).unwrap();
        assert_eq!(r.origins(), [0xC000]);
        assert_eq!(r.locate(0x8001), Some((0, 1)));
        assert_eq!(r.locate(0xC001), Some((0, 1)));
        // Sizes that do not fit the banks of the board.
        for (len, board) in [
            (0xC000, Board::Fixed),
            (0x1000, Board::Fixed),
            (0x2000, Board::Last8),
            (0x9000, Board::Last16),
            (0xC000, Board::Whole32),
            (0x202000, Board::Last8),
        ] {
            assert!(
                Rom::nes(&vec![0; len], board, Cpu::M6502).is_err(),
                "{len:#x}"
            );
        }
        // 32K of MMC1 or UxROM: nothing to switch.
        let r = Rom::nes(&[0; 0x8000], Board::Last16, Cpu::M6502).unwrap();
        assert_eq!(r.origins(), [0x8000]);
        // MMC3: 8K banks; one whose jumps go to $A000 is placed there, the
        // last two are fixed.
        let mut prg = vec![0u8; 0x8000];
        prg[0x2000..0x2003].copy_from_slice(&[0x20, 0x10, 0xA0]);
        let r = Rom::nes(&prg, Board::Last8, Cpu::M6502).unwrap();
        assert_eq!(r.origins(), [0x00_8000, 0x01_A000, 0x02_C000, 0x03_E000]);
        assert_eq!(r.locate(0x01_A010), Some((1, 0x10)));
        assert_eq!(r.locate(0x01_8010), None);
        assert_eq!(r.locate(0x00_D000), Some((2, 0x1000)));
        // 32K banks with no fixed one: the vectors of each are entries.
        let mut prg = vec![0u8; 0x1_0000];
        prg[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        prg[0xFFFC..0xFFFE].copy_from_slice(&[0x00, 0x90]);
        let mut r = Rom::nes(&prg, Board::Whole32, Cpu::M6502).unwrap();
        assert_eq!(r.trace_vectors(), [0x00_8000, 0x01_9000]);
        assert_eq!(r.locate(0x9000), Some((0, 0x1000)));
    }

    #[test]
    fn sizes_are_checked() {
        assert_eq!(Rom::new(&[], Mapping::HiRom).err(), Some(Error::RomSize(0)));
        let big = vec![0; MAX_ROM_BYTES + 1];
        assert!(Rom::new(&big, Mapping::LoRom).is_err());
        let mut r = Rom::new(&[0x60], Mapping::HiRom).unwrap();
        assert_eq!(
            r.add_entry(0xC0_0001, Widths::default()),
            Err(Error::OutsideImage(0xC0_0001))
        );
        assert_eq!(r.add_entry(0x40_0000, Widths::default()), Ok(()));
        assert_eq!(r.disassemble()[0].text, "rts");
    }
}
