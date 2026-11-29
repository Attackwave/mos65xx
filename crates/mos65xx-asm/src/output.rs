//! Output writers: flat binary, Motorola S-Record, Intel Hex.
//!
//! All three consume the assembler's [`Run`]s. The binary spans the image
//! from the lowest to the highest emitted byte, filling gaps between runs
//! with `0xFF` (the pattern most 65xx boards read back from unmapped
//! memory); the load address is not part of the file. The record formats
//! carry addresses and emit only written bytes.
//!
//! An image lies in one 64K bank. In bank zero, the whole address space
//! of every level but the 65816, the record formats use their 16-bit
//! address records. In another bank the S-Records carry 24-bit addresses
//! (`S2`/`S8`), and the Intel Hex file starts with an extended linear
//! address record that names the bank. Every address is validated before
//! encoding. Two runs that overlap are an error in every format. Every
//! record ends with a line feed, the last one included.

use crate::assembler::Run;

/// Gaps between emitted runs are filled with this byte in the flat image.
pub const GAP_FILL: u8 = 0xFF;

/// An address for a diagnostic: four hex digits, or six with a bank byte.
pub(crate) fn address(addr: u32) -> String {
    match addr {
        0..=0xFFFF => format!("${addr:04X}"),
        _ => format!("${addr:06X}"),
    }
}

/// Build the flat image for `runs`: from the lowest emitted address to the
/// highest, gaps filled with [`GAP_FILL`]. No output yields an empty image.
pub fn generate_binary(runs: &[Run]) -> Result<Vec<u8>, String> {
    let blocks = merged_blocks(runs)?;
    let Some(&(start, _)) = blocks.first() else {
        return Ok(Vec::new());
    };
    let mut image = Vec::new();
    for (pc, bytes) in &blocks {
        image.resize((pc - start) as usize, GAP_FILL);
        image.extend_from_slice(bytes);
    }
    Ok(image)
}

/// Consecutive non-empty runs (next `pc` == previous end) are merged into
/// one block, sorted by address, so dense code yields a record per 32/16
/// bytes instead of one per source statement. Overlapping runs, a run
/// that passes the end of its bank or of the 24-bit address space, and
/// runs in more than one bank are errors.
fn merged_blocks(runs: &[Run]) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let mut sorted: Vec<(u32, &Vec<u8>)> = runs
        .iter()
        .filter(|r| !r.bytes.is_empty())
        .map(|r| (r.pc, &r.bytes))
        .collect();
    sorted.sort_by_key(|&(pc, _)| pc);
    let mut blocks: Vec<(u32, Vec<u8>)> = Vec::new();
    for (pc, bytes) in sorted {
        if pc > 0xFF_FFFF || u64::from(pc & 0xFFFF) + bytes.len() as u64 > 0x1_0000 {
            return Err(format!(
                "bytes at {} do not fit in the 64K of their bank",
                address(pc)
            ));
        }
        if let Some((first, _)) = blocks.first()
            && first >> 16 != pc >> 16
        {
            return Err(format!(
                "bytes in bank ${:02X} and in bank ${:02X}: an image holds one bank",
                first >> 16,
                pc >> 16
            ));
        }
        // Both ends fit 24 bits from here on, so the sums cannot overflow.
        if let Some((start, last)) = blocks.last_mut() {
            let last_end = *start + last.len() as u32;
            if pc < last_end {
                return Err(format!(
                    "bytes at {} overlap earlier output (previous span ended at {})",
                    address(pc),
                    address(last_end)
                ));
            }
            if pc == last_end {
                last.extend_from_slice(bytes);
                continue;
            }
        }
        blocks.push((pc, bytes.to_vec()));
    }
    Ok(blocks)
}

/// Motorola S-Record: an `S0` header carrying `name` (cut to 252 bytes),
/// `S1` data records of at most 32 data bytes, and an `S9` termination
/// record with the program start address. With an address above `$FFFF`
/// in play, the data records are `S2` and the termination record is `S8`,
/// both with 24-bit addresses.
pub fn generate_srecord(runs: &[Run], name: &str, start: u32) -> Result<String, String> {
    let blocks = merged_blocks(runs)?;
    if start > 0xFF_FFFF {
        return Err(format!(
            "start address {} does not fit in 24 bits",
            address(start)
        ));
    }
    let wide = start > 0xFFFF || blocks.iter().any(|(pc, _)| *pc > 0xFFFF);
    // The address field: the low two or three bytes, most significant first.
    let address = |addr: u32| addr.to_be_bytes()[if wide { 1 } else { 2 }..].to_vec();
    let (data, termination) = if wide { ('2', '8') } else { ('1', '9') };

    let mut header = vec![0u8, 0];
    header.extend_from_slice(&name.as_bytes()[..name.len().min(252)]);
    let mut out = srec_record('0', &header);

    const MAX_DATA_PER_RECORD: usize = 32;
    for (pc, bytes) in &blocks {
        for (i, chunk) in bytes.chunks(MAX_DATA_PER_RECORD).enumerate() {
            let mut payload = address(pc + (i * MAX_DATA_PER_RECORD) as u32);
            payload.extend_from_slice(chunk);
            out.push_str(&srec_record(data, &payload));
        }
    }
    out.push_str(&srec_record(termination, &address(start)));
    Ok(out)
}

/// One record line: type, byte count, payload (address and data) and
/// checksum. The count covers the payload and the checksum byte. The
/// checksum is the one's complement of the low byte of the sum of count
/// and payload, so all the bytes of a record add up to `$FF`.
fn srec_record(kind: char, payload: &[u8]) -> String {
    let count = (payload.len() + 1) as u8;
    let sum = payload.iter().fold(count, |sum, b| sum.wrapping_add(*b));
    let mut record = format!("S{kind}{count:02X}");
    for b in payload {
        record.push_str(&format!("{b:02X}"));
    }
    record.push_str(&format!("{:02X}\n", !sum));
    record
}

/// Intel Hex: type-00 data records of at most 16 bytes, followed by the
/// end-of-file record. An image in a bank other than zero starts with a
/// type-04 extended linear address record that carries the bank.
pub fn generate_intel_hex(runs: &[Run]) -> Result<String, String> {
    let blocks = merged_blocks(runs)?;
    let mut out = String::new();
    if let Some(bank) = blocks.first().map(|(pc, _)| (pc >> 16) as u16)
        && bank != 0
    {
        out.push_str(&hex_record(0, 0x04, &bank.to_be_bytes()));
    }
    const MAX_DATA_PER_RECORD: usize = 16;
    for (pc, bytes) in &blocks {
        for (i, chunk) in bytes.chunks(MAX_DATA_PER_RECORD).enumerate() {
            let addr = (pc + (i * MAX_DATA_PER_RECORD) as u32) as u16;
            out.push_str(&hex_record(addr, 0x00, chunk));
        }
    }
    out.push_str(&hex_record(0, 0x01, &[]));
    Ok(out)
}

/// One record line: byte count, address, record type, data and checksum.
/// The checksum is the two's complement of the low byte of the sum of all
/// the other bytes, so all the bytes of a record add up to zero.
fn hex_record(addr: u16, kind: u8, data: &[u8]) -> String {
    let mut bytes = vec![data.len() as u8];
    bytes.extend_from_slice(&addr.to_be_bytes());
    bytes.push(kind);
    bytes.extend_from_slice(data);
    let sum = bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b));
    bytes.push(sum.wrapping_neg());
    let mut record = String::from(":");
    for b in &bytes {
        record.push_str(&format!("{b:02X}"));
    }
    record.push('\n');
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pc: u32, bytes: &[u8]) -> Run {
        Run {
            pc,
            bytes: bytes.to_vec(),
        }
    }

    /// Two adjacent runs, then a gap up to `$10`.
    fn runs() -> Vec<Run> {
        vec![
            at(0x00, &[0xA9, 0x12]),
            at(0x02, &[0xEA]),
            at(0x10, &[0x00]),
        ]
    }

    /// The bytes of every record of a file, lines without their prefix.
    fn record_bytes(text: &str, prefix: usize) -> Vec<Vec<u8>> {
        assert!(text.ends_with('\n'), "last record is not terminated");
        text.lines()
            .map(|l| {
                (prefix..l.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&l[i..i + 2], 16).unwrap())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn binary_fills_gaps() {
        let img = generate_binary(&runs()).unwrap();
        assert_eq!(img.len(), 0x11);
        assert_eq!(&img[0..3], &[0xA9, 0x12, 0xEA]);
        assert_eq!(&img[3..0x10], vec![0xFF; 0xD].as_slice());
        assert_eq!(img[0x10], 0x00);
    }

    #[test]
    fn overlap_is_an_error_in_every_format() {
        let rs = vec![at(0, &[0, 0, 0]), at(2, &[0])];
        assert!(generate_binary(&rs).is_err());
        assert!(generate_srecord(&rs, "t", 0).is_err());
        assert!(generate_intel_hex(&rs).is_err());
    }

    #[test]
    fn binary_spans_the_emitted_bytes() {
        // Source order is not address order, and the image does not start
        // at address zero.
        let rs = vec![at(0xC004, &[4, 5]), at(0xC000, &[1]), at(0xC001, &[2])];
        assert_eq!(generate_binary(&rs).unwrap(), [1, 2, 0xFF, 0xFF, 4, 5]);
        assert_eq!(generate_binary(&[]).unwrap(), Vec::<u8>::new());
        assert_eq!(generate_binary(&[at(0xFFFF, &[1])]).unwrap(), [1]);
    }

    #[test]
    fn addresses_beyond_16_bits_are_errors() {
        for rs in [
            // Past the end of a bank, beyond 24 bits, and in two banks.
            vec![at(0xFFFF, &[1, 2])],
            vec![at(0x01_FFFF, &[1, 2])],
            vec![at(0x100_0000, &[1])],
            vec![at(u32::MAX, &[1, 2]), at(u32::MAX, &[3])],
            vec![at(0x8000, &[1]), at(0x01_8000, &[2])],
        ] {
            assert!(generate_binary(&rs).is_err());
            assert!(generate_srecord(&rs, "t", 0).is_err());
            assert!(generate_intel_hex(&rs).is_err());
        }
        assert!(generate_srecord(&runs(), "t", 0x100_0000).is_err());
    }

    #[test]
    fn a_bank_other_than_zero_uses_24_bit_addresses() {
        let rs = [at(0x01_8000, &[0xA9, 0x12]), at(0x01_8010, &[0x60])];
        // The flat image is the same whatever the bank.
        let mut image = vec![0xA9, 0x12];
        image.resize(16, GAP_FILL);
        image.push(0x60);
        assert_eq!(generate_binary(&rs).unwrap(), image);
        assert_eq!(
            generate_srecord(&rs, "t", 0x01_8000).unwrap(),
            "S00400007487\nS206018000A912BD\nS2050180106009\nS8040180007A\n"
        );
        assert_eq!(
            generate_intel_hex(&rs).unwrap(),
            ":020000040001F9\n:02800000A912C3\n:01801000600F\n:00000001FF\n"
        );
        // An image in bank zero with a start address in another bank.
        let srec = generate_srecord(&runs(), "t", 0x01_0000).unwrap();
        assert!(
            srec.contains("\nS2") && srec.ends_with("S804010000FA\n"),
            "{srec}"
        );
    }

    #[test]
    fn srecord() {
        // Reference: a header named "HDR", six bytes at $C000, start $C000.
        let rs = [at(0xC000, &[0xA9, 0x12, 0x8D, 0x00, 0x02, 0x60])];
        assert_eq!(
            generate_srecord(&rs, "HDR", 0xC000).unwrap(),
            "S00600004844521B\nS109C000A9128D0002608C\nS903C0003C\n"
        );
        // The canonical empty terminator.
        assert!(
            generate_srecord(&[], "", 0)
                .unwrap()
                .ends_with("S9030000FC\n")
        );

        let s = generate_srecord(&runs(), "mos", 0).unwrap();
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[0].starts_with("S0060000") && lines[0].contains("6D6F73"));
        // The runs at 0x00 and 0x02 are adjacent: one record of 3 bytes.
        assert!(lines[1].starts_with("S1060000A912EA"));
        assert!(lines[2].starts_with("S104001000"));
        assert_eq!(lines.len(), 4);
        for record in record_bytes(&s, 2) {
            // Count byte, then that many bytes; all of them sum to $FF.
            assert_eq!(usize::from(record[0]), record.len() - 1);
            assert_eq!(record.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0xFF);
        }
        // 33 bytes: a full record of 32 and one more.
        let long = generate_srecord(&[at(0x100, &[0x55; 33])], "", 0).unwrap();
        let lines: Vec<&str> = long.lines().collect();
        assert!(lines[1].starts_with("S1230100") && lines[2].starts_with("S104012055"));
    }

    #[test]
    fn intel_hex() {
        let rs = [at(0xC000, &[0xA9, 0x01, 0x60])];
        assert_eq!(
            generate_intel_hex(&rs).unwrap(),
            ":03C00000A9016033\n:00000001FF\n"
        );
        assert_eq!(generate_intel_hex(&[]).unwrap(), ":00000001FF\n");

        let h = generate_intel_hex(&runs()).unwrap();
        let lines: Vec<&str> = h.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with(":03000000A912EA"));
        assert!(lines[1].starts_with(":0100100000"));
        for record in record_bytes(&h, 1) {
            assert_eq!(usize::from(record[0]), record.len() - 5);
            assert_eq!(record.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
        }
        // 17 bytes: a full record of 16 and one more.
        let long = generate_intel_hex(&[at(0x100, &[0x55; 17])]).unwrap();
        let lines: Vec<&str> = long.lines().collect();
        assert!(lines[0].starts_with(":10010000") && lines[1].starts_with(":0101100055"));
    }
}
