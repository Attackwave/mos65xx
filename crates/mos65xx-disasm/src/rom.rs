//! A cartridge ROM of the 65816, traced across its banks.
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

use mos65xx_core::Cpu;
use mos65xx_core::opcodes::Widths;

use crate::disassembler::{
    DisassembledLine, Disassembler, Error, Findings, Hints, Segment, Warning, trace, vector_targets,
};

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
    /// still counts through the rest. Where only one candidate has a
    /// reset vector into the ROM area at all, it wins on that alone.
    pub fn detect(rom: &[u8]) -> Option<Mapping> {
        match (
            header_score(rom, Mapping::LoRom),
            header_score(rom, Mapping::HiRom),
        ) {
            (Some(_), None) => Some(Mapping::LoRom),
            (None, Some(_)) => Some(Mapping::HiRom),
            (Some(lo), Some(hi)) if lo >= MIN_SCORE && lo > hi => Some(Mapping::LoRom),
            (Some(lo), Some(hi)) if hi >= MIN_SCORE && hi > lo => Some(Mapping::HiRom),
            _ => None,
        }
    }
}

/// The least score a header needs: a matching map mode and one more
/// sign, or the checksum pair.
const MIN_SCORE: u32 = 3;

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

/// A ROM cut into its pieces, disassembled together.
pub struct Rom {
    mapping: Mapping,
    pieces: Vec<Disassembler>,
    entries: Vec<(u32, Widths)>,
    traced: bool,
    hints: Hints,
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
            mapping,
            pieces,
            entries: Vec::new(),
            traced: false,
            hints: Hints::default(),
        })
    }

    /// The address each piece is disassembled at, in the order of the ROM.
    pub fn origins(&self) -> Vec<u32> {
        self.pieces.iter().map(Disassembler::origin).collect()
    }

    /// The piece and offset that hold `addr`.
    fn locate(&self, addr: u32) -> Option<(usize, usize)> {
        let (index, off) = self.mapping.place(addr)?;
        (off < self.pieces.get(index)?.data().len()).then_some((index, off))
    }

    fn read(&self, addr: u32) -> Option<u8> {
        self.locate(addr).map(|(i, off)| self.pieces[i].data()[off])
    }

    /// Name an address of a piece, as [`Disassembler::add_label`] does. A
    /// name for an address outside the pieces is not needed for any
    /// line and is dropped.
    pub fn add_label(&mut self, addr: u32, name: &str) -> Result<(), Error> {
        match self.pieces.iter_mut().find(|p| {
            addr.checked_sub(p.origin())
                .is_some_and(|off| (off as usize) < p.data().len())
        }) {
            Some(piece) => piece.add_label(addr, name),
            None if addr > Cpu::M65816.max_address() => Err(Error::NoSuchAddress {
                address: addr,
                cpu: Cpu::M65816,
            }),
            None => Ok(()),
        }
    }

    /// Mark `start..=end` as data, in the addresses of the pieces.
    pub fn add_data(&mut self, start: u32, end: u32) -> Result<(), Error> {
        for piece in &mut self.pieces {
            piece.add_data(start, end)?;
        }
        Ok(())
    }

    /// Trace from `addr`, which the mapping has to place in the ROM, with
    /// the register `widths` there.
    pub fn add_entry(&mut self, addr: u32, widths: Widths) -> Result<(), Error> {
        if self.locate(addr).is_none() {
            return Err(Error::OutsideImage(addr));
        }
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
                if self.locate(target).is_some() {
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
    pub fn trace_vectors(&mut self) -> Vec<u32> {
        self.traced = true;
        let added = vector_targets(Cpu::M65816, |addr| self.read(addr));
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
            .map(|p| Segment {
                data: p.data(),
                origin: p.origin(),
                marked: p.marked(),
            })
            .collect();
        Some(trace(
            Cpu::M65816,
            &segments,
            &self.entries,
            &self.hints,
            |addr| self.locate(addr),
        ))
    }

    /// What tracing found questionable, ordered by address. Empty
    /// without tracing.
    pub fn warnings(&self) -> Vec<Warning> {
        self.findings().warnings
    }

    /// The lines of every piece, in the order of the ROM.
    pub fn disassemble(&self) -> Vec<DisassembledLine> {
        match self.layouts() {
            Some(layouts) => self
                .pieces
                .iter()
                .zip(layouts)
                .flat_map(|(piece, layout)| piece.disassemble_with(layout))
                .collect(),
            None => self.pieces.iter().flat_map(|p| p.disassemble()).collect(),
        }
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
        // Labels and data go to the piece that holds them.
        r.add_label(0x01_8004, "spare").unwrap();
        r.add_label(0x7E_0000, "ram").unwrap();
        r.add_data(0x01_8003, 0x01_8003).unwrap();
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
        // An empty header, but only one place has a reset vector.
        let mut bare = vec![0; 0x2_0000];
        bare[0x7FFD] = 0x80;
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
