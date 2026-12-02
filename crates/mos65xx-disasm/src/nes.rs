//! The header of an iNES or NES 2.0 file, and the board its mapper number
//! stands for.
//!
//! A file is a 16-byte header, an optional 512-byte trainer, the program
//! ROM (PRG) in 16K units and the character ROM (CHR) in 8K units. Only
//! the PRG holds code; [`crate::rom::Rom::nes`] disassembles it.

use std::ops::Range;

use crate::disassembler::Error;

/// The bytes of the header, and of the trainer that may follow it.
const HEADER_BYTES: usize = 16;
const TRAINER_BYTES: usize = 512;
/// The units of the PRG and CHR sizes.
const PRG_UNIT: usize = 0x4000;
const CHR_UNIT: usize = 0x2000;

/// A size of NES 2.0 in bytes: the low byte from bytes 4 or 5 and the
/// high nibble from byte 9 count `unit`s, unless the nibble is `$F`; then
/// the low byte is `EEEEEEMM`, for 2^E × (MM × 2 + 1) bytes. None for a
/// size beyond the address space of the host.
fn nes2_size(low: u8, high: u8, unit: usize) -> Option<usize> {
    if high == 0x0F {
        let multiplier = usize::from(low & 3) * 2 + 1;
        1usize
            .checked_shl(u32::from(low >> 2))?
            .checked_mul(multiplier)
    } else {
        (usize::from(high) << 8 | usize::from(low)).checked_mul(unit)
    }
}

/// How a board places its PRG in `$8000`–`$FFFF`, as far as tracing
/// needs it: which banks are fixed, and where the others are switched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Board {
    /// Up to 32K that never move, a 16K PRG mirrored at `$8000` and
    /// `$C000`: NROM, and boards that switch only CHR (CNROM).
    Fixed,
    /// 16K banks switched in at `$8000`, the last one fixed at `$C000`:
    /// UxROM, and MMC1 in the mode it powers up in.
    Last16,
    /// MMC1 with more than 256K (SUROM, SXROM): two halves of 256K, each
    /// laid out as [`Board::Last16`] with its own last bank fixed at
    /// `$C000`. Bit 4 of a CHR bank register picks the half.
    Halves16,
    /// 8K banks switched in at `$8000` or `$A000`, the last two fixed at
    /// `$C000` and `$E000`: MMC3 in PRG mode 0.
    Last8,
    /// 32K banks switched in at `$8000`, none fixed: AxROM, BNROM,
    /// GxROM, Color Dreams.
    Whole32,
}

impl Board {
    /// The board of iNES mapper `mapper`, for those whose PRG switching
    /// is known here.
    pub fn of_mapper(mapper: u16) -> Option<Board> {
        Some(match mapper {
            0 | 3 | 87 | 185 => Board::Fixed,
            1 | 2 | 71 | 94 => Board::Last16,
            4 | 118 | 119 => Board::Last8,
            7 | 11 | 34 | 66 | 79 => Board::Whole32,
            _ => return None,
        })
    }

    /// The mapper numbers [`Board::of_mapper`] knows, for messages.
    pub const KNOWN: &'static str = "0-4, 7, 11, 34, 66, 71, 79, 87, 94, 118, 119, 185";
}

/// How a program switches PRG banks: which writes do it, and the bank
/// they select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// A write to an address `a` with `a & decode == matches` selects
    /// bank `value >> shift & mask`.
    Latch {
        decode: u16,
        matches: u16,
        shift: u8,
        mask: u8,
    },
    /// MMC1: five writes of one bit each to `$8000`–`$FFFF`; the fifth,
    /// if to `$E000`–`$FFFF`, selects the bank at `$8000` with the low
    /// four bits. A write with bit 7 set starts over.
    Serial,
    /// MMC3: a write to an even address in `$8000`–`$9FFF` selects a
    /// register, one to an odd address sets it; registers 6 and 7 hold
    /// the banks at `$8000` and `$A000` in PRG mode 0. A selection with
    /// bit 6 set, PRG mode 1, leaves the register unknown.
    Select,
}

/// What a board remembers between writes along one path: how many bits
/// MMC1 has shifted in and which, the low bits of its PRG bank and bit 4
/// of its first CHR bank, or the register MMC3 has selected, and the
/// banks MMC3 has at `$8000` and `$A000`. Where a path starts, MMC1 has
/// shifted in nothing and the rest is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Latch {
    count: Option<u8>,
    bits: Option<u8>,
    /// Which of the bits MMC1 has shifted in are known.
    known: u8,
    prg: [Option<u8>; 2],
    low: Option<u8>,
    pub(crate) half: Option<u8>,
}

impl Default for Latch {
    fn default() -> Self {
        Latch {
            count: Some(0),
            bits: None,
            known: 0,
            prg: [None; 2],
            low: None,
            half: None,
        }
    }
}

impl Latch {
    /// Forget what the path cannot be sure of past a conditional branch,
    /// whose paths may have looped: everything but an empty MMC1 shift
    /// register. True if bits were shifted in, so that the writes of a
    /// loop may have selected some bank.
    pub fn branch(&mut self) -> bool {
        let cut = self.count != Some(0);
        *self = Latch {
            count: self.count.filter(|&c| c == 0),
            bits: None,
            known: 0,
            ..*self
        };
        cut
    }

    /// A board of which nothing is known, past a write that may have
    /// gone to any of its registers.
    pub fn lost() -> Self {
        Latch {
            count: None,
            ..Latch::default()
        }
    }

    /// Forget the banks, past a call that may switch them.
    pub fn forget_banks(&mut self) {
        (self.prg, self.low, self.half) = ([None; 2], None, None);
    }

    /// On MMC1 with two halves: take what code running in `bank` tells
    /// where nothing is known, its half, and with `switched` (it runs at
    /// `$8000`) its low bits.
    pub fn seed(&mut self, bank: u8, switched: bool) {
        self.half.get_or_insert(bank & 0x10);
        if switched {
            self.low.get_or_insert(bank & 0x0F);
        }
    }

    /// MMC1 with nothing shifted in.
    fn restart(&mut self) {
        (self.count, self.bits, self.known) = (Some(0), None, 0);
    }

    /// On MMC1 with two halves, the bank at `$8000`, if known.
    pub fn bank(&self) -> Option<u8> {
        self.half.zip(self.low).map(|(half, low)| half | low)
    }

    /// The bank MMC3 has at `addr`, if one of its two switched windows
    /// and known.
    pub fn bank_at(&self, addr: u16) -> Option<u8> {
        (0x8000..0xC000)
            .contains(&addr)
            .then(|| self.prg[usize::from(addr >= 0xA000)])
            .flatten()
    }
}

impl Switch {
    /// How the board of iNES mapper `mapper` switches PRG banks; None for
    /// boards that do not.
    pub fn of_mapper(mapper: u16) -> Option<Switch> {
        let latch = |decode, matches, shift, mask| Switch::Latch {
            decode,
            matches,
            shift,
            mask,
        };
        Some(match mapper {
            1 => Switch::Serial,
            4 | 118 | 119 => Switch::Select,
            2 | 34 => latch(0x8000, 0x8000, 0, 0xFF),
            7 => latch(0x8000, 0x8000, 0, 0x07),
            11 => latch(0x8000, 0x8000, 0, 0x03),
            66 => latch(0x8000, 0x8000, 4, 0x03),
            71 => latch(0xC000, 0xC000, 0, 0xFF),
            79 => latch(0xE100, 0x4100, 3, 0x01),
            94 => latch(0x8000, 0x8000, 2, 0x07),
            _ => return None,
        })
    }

    /// A write of `value` (None if unknown) to `addr`, with the board in
    /// `latch`: None if it selects no PRG bank, else the bank it selects,
    /// None if unknown. `rmw` tells a read-modify-write instruction,
    /// which writes twice: MMC1 takes the first, the unchanged byte, and
    /// programs use it to start over.
    pub fn write(
        self,
        latch: &mut Latch,
        addr: u16,
        value: Option<u8>,
        rmw: bool,
    ) -> Option<Option<u8>> {
        match self {
            Switch::Latch {
                decode,
                matches,
                shift,
                mask,
            } => (addr & decode == matches)
                .then(|| value.filter(|_| !rmw).map(|v| v >> shift & mask)),
            Switch::Serial if addr < 0x8000 => None,
            Switch::Serial if rmw || value.is_some_and(|v| v & 0x80 != 0) => {
                latch.restart();
                None
            }
            // Past a cut sequence, any fifth write may be this one.
            Switch::Serial if latch.count.is_none() => (addr >= 0xE000).then_some(None),
            Switch::Serial => {
                let count = latch.count.unwrap_or(0);
                let (known, so_far) = match count {
                    0 => (0, 0),
                    _ => (latch.known, latch.bits.unwrap_or(0)),
                };
                // Each bit is known on its own: a half needs only bit 4.
                let (known, bits) = match value {
                    Some(v) => (known | 1 << count, so_far | (v & 1) << count),
                    None => (known, so_far),
                };
                if count < 4 {
                    *latch = Latch {
                        count: Some(count + 1),
                        bits: Some(bits),
                        known,
                        ..*latch
                    };
                    return None;
                }
                latch.restart();
                let part = |mask: u8| (known & mask == mask).then_some(bits & mask);
                match addr {
                    0xE000.. => {
                        latch.low = part(0x0F);
                        Some(latch.low)
                    }
                    // Simplification: only the first CHR register picks
                    // the half, as in 8K CHR mode.
                    0xA000..0xC000 => {
                        latch.half = part(0x10);
                        None
                    }
                    _ => None,
                }
            }
            Switch::Select if !(0x8000..0xA000).contains(&addr) => None,
            // Bit 6 selects PRG mode 1, which swaps $8000 and $C000; it
            // is not followed, so the register counts as unknown.
            Switch::Select if addr & 1 == 0 => {
                latch.bits = value.filter(|v| !rmw && v & 0x40 == 0);
                None
            }
            // An unknown register may be one of the PRG banks.
            Switch::Select => match latch.bits.map(|r| r & 7) {
                Some(r @ (6 | 7)) => {
                    let bank = value.filter(|_| !rmw);
                    latch.prg[usize::from(r - 6)] = bank;
                    Some(bank)
                }
                Some(_) => None,
                None => {
                    latch.prg = [None; 2];
                    Some(None)
                }
            },
        }
    }
}

/// What the header of a file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub mapper: u16,
    /// Where the PRG lies in the file.
    pub prg: Range<usize>,
    /// Bytes 7 to 15 hold something other than iNES fields (an old
    /// dumper's signature, say), so only byte 6 gives the mapper.
    pub archaic: bool,
    pub nes2: bool,
}

impl Header {
    /// The header of `file`. The PRG has to be in the file; the CHR after
    /// it is not read and may be cut short.
    pub fn parse(file: &[u8]) -> Result<Header, Error> {
        if !file.starts_with(b"NES\x1A") {
            return Err(Error::BadHeader("not an iNES file"));
        }
        let h = file
            .get(..HEADER_BYTES)
            .ok_or(Error::BadHeader("the iNES header is cut short"))?;
        let start = HEADER_BYTES + if h[6] & 0x04 != 0 { TRAINER_BYTES } else { 0 };
        // The rules of the NES 2.0 specification for telling the formats
        // apart: NES 2.0 only where the sizes it gives fit the file, since
        // an old dumper's signature can look like its marker. A signature
        // can make tiny sizes that fit, too: where the file is exactly
        // what iNES sizes say and not what NES 2.0 sizes say, it is iNES.
        let prg2 = nes2_size(h[4], h[9] & 0x0F, PRG_UNIT);
        let chr2 = nes2_size(h[5], h[9] >> 4, CHR_UNIT);
        let end2 = prg2
            .zip(chr2)
            .and_then(|(prg, chr)| start.checked_add(prg)?.checked_add(chr));
        let end1 = start + usize::from(h[4]) * PRG_UNIT + usize::from(h[5]) * CHR_UNIT;
        let nes2 = h[7] & 0x0C == 0x08
            && end2.is_some_and(|end| end <= file.len())
            && (end1 != file.len() || end2 == Some(file.len()));
        let archaic = !nes2 && (h[7] & 0x0C != 0 || h[12..16].iter().any(|&b| b != 0));
        let mut mapper = u16::from(h[6] >> 4);
        if !archaic {
            mapper |= u16::from(h[7] & 0xF0);
        }
        let len = if nes2 {
            mapper |= u16::from(h[8] & 0x0F) << 8;
            prg2.unwrap_or(0)
        } else {
            usize::from(h[4]) * PRG_UNIT
        };
        if len == 0 {
            return Err(Error::BadHeader("the header gives no PRG"));
        }
        let prg = start..start + len;
        if prg.end > file.len() {
            return Err(Error::BadHeader("the file ends inside the PRG"));
        }
        Ok(Header {
            mapper,
            prg,
            archaic,
            nes2,
        })
    }

    /// The board the mapper number stands for, and for MMC1 the PRG size.
    pub fn board(&self) -> Result<Board, Error> {
        match Board::of_mapper(self.mapper) {
            Some(Board::Last16) if self.mapper == 1 && self.prg.len() > 0x4_0000 => {
                Ok(Board::Halves16)
            }
            board => board.ok_or(Error::Mapper(self.mapper)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(header: [u8; 16], prg_units: usize, trainer: bool) -> Vec<u8> {
        let mut f = header.to_vec();
        f.resize(16 + usize::from(trainer) * 512 + prg_units * PRG_UNIT, 0);
        f
    }

    #[test]
    fn headers_tell_mapper_and_prg() {
        // MMC3 (mapper 4: low nibble in byte 6, high in byte 7), 2 units.
        let mut h = *b"NES\x1A\x02\x01\x40\x00\0\0\0\0\0\0\0\0";
        let parsed = Header::parse(&file(h, 2, false)).unwrap();
        assert_eq!(parsed.mapper, 4);
        assert_eq!(parsed.prg, 16..16 + 0x8000);
        assert_eq!(parsed.board(), Ok(Board::Last8));
        // A trainer moves the PRG.
        h[6] |= 0x04;
        assert_eq!(
            Header::parse(&file(h, 2, true)).unwrap().prg.start,
            16 + 512
        );
        // Mapper 66 needs byte 7.
        h = *b"NES\x1A\x01\x01\x20\x40\0\0\0\0\0\0\0\0";
        assert_eq!(Header::parse(&file(h, 1, false)).unwrap().mapper, 66);
        // An old dumper's signature in bytes 7-15: byte 7 is ignored, so
        // the 'D' does not make mapper 1 into 65.
        h = *b"NES\x1A\x01\x01\x10DiskDude!";
        let parsed = Header::parse(&file(h, 1, false)).unwrap();
        assert!(parsed.archaic);
        assert_eq!(parsed.mapper, 1);
        // MMC1 beyond 256K switches two halves.
        assert_eq!(parsed.board(), Ok(Board::Last16));
        h = *b"NES\x1A\x20\x00\x10\x00\0\0\0\0\0\0\0\0";
        let parsed = Header::parse(&file(h, 0x20, false)).unwrap();
        assert_eq!(parsed.board(), Ok(Board::Halves16));
        // NES 2.0: mapper bits 8-11 in byte 8, PRG size bits 8-11 in 9.
        h = *b"NES\x1A\x00\x00\x00\x08\x01\x01\0\0\0\0\0\0";
        let parsed = Header::parse(&file(h, 0x100, false)).unwrap();
        assert!(parsed.nes2);
        assert_eq!(parsed.mapper, 0x100);
        assert_eq!(parsed.board(), Err(Error::Mapper(0x100)));
        assert_eq!(parsed.prg.len(), 0x100 * PRG_UNIT);
    }

    #[test]
    fn bad_headers_are_refused() {
        let h = *b"NES\x1A\x02\x00\0\0\0\0\0\0\0\0\0\0";
        let bad = |f: &[u8]| Header::parse(f).err();
        assert_eq!(bad(b"NES"), Some(Error::BadHeader("not an iNES file")));
        assert_eq!(
            bad(b"NES\x1A\x01"),
            Some(Error::BadHeader("the iNES header is cut short"))
        );
        assert_eq!(bad(&[0; 64]), Some(Error::BadHeader("not an iNES file")));
        assert_eq!(
            bad(&file(h, 1, false)),
            Some(Error::BadHeader("the file ends inside the PRG"))
        );
        let mut none = h;
        none[4] = 0;
        assert_eq!(
            bad(&file(none, 0, false)),
            Some(Error::BadHeader("the header gives no PRG"))
        );
        // Exponent and multiplier, 2^16 × 1, more than the file holds:
        // not NES 2.0 then, and byte 4 counts 16K units.
        let mut exponent = h;
        exponent[4] = 0x40;
        exponent[7] = 0x08;
        exponent[9] = 0x0F;
        assert_eq!(
            bad(&file(exponent, 2, false)),
            Some(Error::BadHeader("the file ends inside the PRG"))
        );
    }

    #[test]
    fn nes2_sizes_have_to_fit_the_file() {
        // 2^15 × 1 = 32K given as exponent and multiplier.
        let h = *b"NES\x1A\x3C\x00\x00\x08\0\x0F\0\0\0\0\0\0";
        let parsed = Header::parse(&file(h, 2, false)).unwrap();
        assert!(parsed.nes2);
        assert_eq!(parsed.prg.len(), 0x8000);
        // A dumper's signature whose byte 7 looks like the NES 2.0 marker
        // and whose byte 9 gives a size beyond the file: archaic iNES, so
        // the 16 units of byte 4 and mapper 1 from byte 6.
        let h = *b"NES\x1A\x10\x00\x13\x78\xA9\xFFNi0330";
        let parsed = Header::parse(&file(h, 16, false)).unwrap();
        assert!(!parsed.nes2 && parsed.archaic);
        assert_eq!((parsed.mapper, parsed.prg.len()), (1, 16 * PRG_UNIT));
    }

    #[test]
    fn writes_select_banks() {
        let write = |switch: Switch, latch: &mut Latch, writes: &[(u16, Option<u8>)]| {
            writes
                .iter()
                .map(|&(addr, value)| switch.write(latch, addr, value, false))
                .collect::<Vec<_>>()
        };
        // GxROM: bits 4-5 anywhere in $8000-$FFFF; nothing below.
        let gxrom = Switch::of_mapper(66).unwrap();
        let mut latch = Latch::default();
        assert_eq!(
            write(
                gxrom,
                &mut latch,
                &[(0xFFF0, Some(0x31)), (0x6000, Some(0x31)), (0x8000, None)]
            ),
            [Some(Some(3)), None, Some(None)]
        );
        // NINA-03/06: $4100 with A8 set, not $4000.
        let nina = Switch::of_mapper(79).unwrap();
        assert_eq!(
            nina.write(&mut latch, 0x5100, Some(8), false),
            Some(Some(1))
        );
        assert_eq!(nina.write(&mut latch, 0x4000, Some(8), false), None);
        // A read-modify-write leaves a latch unknown.
        assert_eq!(
            gxrom.write(&mut latch, 0x8000, Some(0x10), true),
            Some(None)
        );
        // MMC1: five bits, low first; the fifth to $E000 selects the bank.
        let mmc1 = Switch::of_mapper(1).unwrap();
        let mut latch = Latch::default();
        let bits = |value: u8, last: u16| -> Vec<(u16, Option<u8>)> {
            (0..5)
                .map(|i| (if i == 4 { last } else { 0xE000 }, Some(value >> i)))
                .collect()
        };
        assert_eq!(
            write(mmc1, &mut latch, &bits(0x0B, 0xE000))[4],
            Some(Some(0x0B))
        );
        // To $A000 it sets a CHR bank.
        assert_eq!(write(mmc1, &mut latch, &bits(0x0B, 0xA000))[4], None);
        // Bit 7 starts over, as does a read-modify-write.
        write(mmc1, &mut latch, &bits(0x01, 0xE000)[..2]);
        assert_eq!(write(mmc1, &mut latch, &[(0x8000, Some(0x80))]), [None]);
        assert_eq!(
            write(mmc1, &mut latch, &bits(0x05, 0xE000))[4],
            Some(Some(5))
        );
        write(mmc1, &mut latch, &bits(0x01, 0xE000)[..3]);
        assert_eq!(mmc1.write(&mut latch, 0x8000, None, true), None);
        assert_eq!(
            write(mmc1, &mut latch, &bits(0x06, 0xE000))[4],
            Some(Some(6))
        );
        // One unknown bit makes the bank unknown.
        let mut some = bits(0x06, 0xE000);
        some[2].1 = None;
        assert_eq!(write(mmc1, &mut latch, &some)[4], Some(None));
        // A branch between the writes cuts the sequence: from then on, any
        // write to $E000 may select some bank.
        write(mmc1, &mut latch, &bits(0x01, 0xE000)[..1]);
        assert!(latch.branch());
        assert_eq!(write(mmc1, &mut latch, &[(0xA000, Some(0)); 5]), [None; 5]);
        assert_eq!(write(mmc1, &mut latch, &[(0xE000, Some(0))]), [Some(None)]);
        // Past a branch with no bits shifted in, nothing is lost.
        let mut latch = Latch::default();
        assert!(!latch.branch());
        assert_eq!(
            write(mmc1, &mut latch, &bits(0x03, 0xFFFF))[4],
            Some(Some(3))
        );
        // MMC3: registers 6 and 7 are PRG banks, 0-5 CHR banks; an unknown
        // register may be either, until a branch forgets it.
        let mmc3 = Switch::of_mapper(4).unwrap();
        let mut latch = Latch::default();
        assert_eq!(
            write(
                mmc3,
                &mut latch,
                &[(0x8001, Some(9)), (0x8000, Some(0x06)), (0x8001, Some(9))]
            ),
            [Some(None), None, Some(Some(9))]
        );
        assert_eq!(
            write(
                mmc3,
                &mut latch,
                &[(0x8000, Some(2)), (0x8001, Some(9)), (0xA001, Some(9))]
            ),
            [None, None, None]
        );
        // Each of the two windows keeps its bank, past a branch too; a
        // write to an unknown register forgets both.
        write(mmc3, &mut latch, &[(0x8000, Some(7)), (0x8001, Some(4))]);
        let banks = |latch: &Latch| [0x8000, 0xBFFF, 0xC000].map(|a| latch.bank_at(a));
        assert_eq!(banks(&latch), [Some(9), Some(4), None]);
        assert!(!latch.branch());
        assert_eq!(banks(&latch), [Some(9), Some(4), None]);
        assert_eq!(write(mmc3, &mut latch, &[(0x8001, Some(1))]), [Some(None)]);
        assert_eq!(banks(&latch), [None; 3]);
        // PRG mode 1 is not followed: register 6 then selects nothing known.
        assert_eq!(
            write(mmc3, &mut latch, &[(0x8000, Some(0x46)), (0x8001, Some(2))]),
            [None, Some(None)]
        );
        assert_eq!(banks(&latch), [None; 3]);
        assert_eq!(Switch::of_mapper(0), None);
    }
}
