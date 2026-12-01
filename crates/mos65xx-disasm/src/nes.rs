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
        let h = file
            .get(..HEADER_BYTES)
            .filter(|h| h.starts_with(b"NES\x1A"))
            .ok_or(Error::BadHeader("not an iNES file"))?;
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

    /// The board the mapper number stands for.
    pub fn board(&self) -> Result<Board, Error> {
        Board::of_mapper(self.mapper).ok_or(Error::Mapper(self.mapper))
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
}
