//! Output writers: flat binary, Motorola S-Record, Intel Hex.
//!
//! All three consume the assembler's [`Run`]s. The binary spans the image
//! from the lowest to the highest emitted byte, filling gaps between runs
//! with `0xFF` (the pattern most 65xx boards read back from unmapped
//! memory); the load address is not part of the file. The record formats
//! carry addresses and emit only written bytes.
//!
//! The 65xx space is 16-bit, so the record formats use 16-bit address
//! records only, and every address is validated to fit before encoding.
//! Two runs that overlap are an error in every format.

use crate::assembler::Run;

/// Gaps between emitted runs are filled with this byte in the flat image.
pub const GAP_FILL: u8 = 0xFF;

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
/// bytes instead of one per source statement. Overlapping runs and bytes
/// beyond `$FFFF` are errors.
fn merged_blocks(runs: &[Run]) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let mut sorted: Vec<(u32, &Vec<u8>)> = runs
        .iter()
        .filter(|r| !r.bytes.is_empty())
        .map(|r| (r.pc, &r.bytes))
        .collect();
    sorted.sort_by_key(|&(pc, _)| pc);
    let mut blocks: Vec<(u32, Vec<u8>)> = Vec::new();
    for (pc, bytes) in sorted {
        if let Some((start, last)) = blocks.last_mut() {
            let last_end = *start + last.len() as u32;
            if pc < last_end {
                return Err(format!(
                    "bytes at ${pc:04X} overlap earlier output (previous span ended at ${last_end:04X})"
                ));
            }
            if pc == last_end {
                last.extend_from_slice(bytes);
                continue;
            }
        }
        blocks.push((pc, bytes.to_vec()));
    }
    for (pc, bytes) in &blocks {
        if *pc as usize + bytes.len() > 0x10000 {
            return Err(format!("bytes at ${pc:04X} do not fit in 16 bits"));
        }
    }
    Ok(blocks)
}

/// Motorola S-Record: an `S0` header carrying `name` (cut to 252 bytes),
/// `S1` data records of at most 32 data bytes, and an `S9` termination
/// record with the program start address.
pub fn generate_srecord(runs: &[Run], name: &str, start: u32) -> Result<String, String> {
    let blocks = merged_blocks(runs)?;
    let name_bytes = &name.as_bytes()[..name.len().min(252)];
    let mut data = vec![0u8, 0];
    data.extend_from_slice(name_bytes);
    let count = (data.len() + 1) as u8;
    let mut out = format!("S0{:02X}", count);
    for b in &data {
        out.push_str(&format!("{b:02X}"));
    }
    out.push_str(&format!("{:02X}", srec_checksum(count, &data)));

    const MAX_DATA_PER_RECORD: usize = 32;
    for (pc, bytes) in &blocks {
        for (i, chunk) in bytes.chunks(MAX_DATA_PER_RECORD).enumerate() {
            let addr = pc + (i * MAX_DATA_PER_RECORD) as u32;
            out.push('\n');
            out.push_str(&encode_s1(addr, chunk));
        }
    }

    // S9: 2-byte address + checksum, address width fixed by the record type.
    let addr = [(start >> 8) as u8, start as u8];
    let count = 3u8;
    out.push('\n');
    out.push_str(&format!("S9{count:02X}{:02X}{:02X}", addr[0], addr[1]));
    out.push_str(&format!("{:02X}", srec_checksum(count, &addr)));
    Ok(out)
}

fn encode_s1(addr: u32, data: &[u8]) -> String {
    let count = (2 + data.len() + 1) as u8;
    let mut record = format!("S1{count:02X}{addr:04X}");
    for b in data {
        record.push_str(&format!("{b:02X}"));
    }
    let mut payload = vec![(addr >> 8) as u8, addr as u8];
    payload.extend_from_slice(data);
    record.push_str(&format!("{:02X}", srec_checksum(count, &payload)));
    record
}

/// Two's-complement checksum over the count byte and all payload bytes.
fn srec_checksum(count: u8, bytes: &[u8]) -> u8 {
    let sum: u32 = bytes.iter().map(|b| *b as u32).sum::<u32>() + count as u32;
    ((!sum + 1) & 0xFF) as u8
}

/// Intel Hex: type-00 data records of at most 16 bytes, followed by the
/// end-of-file record. No extended-address records: the 65xx space is
/// 16-bit.
pub fn generate_intel_hex(runs: &[Run]) -> Result<String, String> {
    let blocks = merged_blocks(runs)?;
    let mut out = String::new();
    const MAX_DATA_PER_RECORD: usize = 16;
    for (pc, bytes) in &blocks {
        for (i, chunk) in bytes.chunks(MAX_DATA_PER_RECORD).enumerate() {
            let addr = (pc + (i * MAX_DATA_PER_RECORD) as u32) as u16;
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&encode_hex_data(addr, chunk));
        }
    }
    out.push('\n');
    out.push_str(":00000001FF");
    Ok(out)
}

fn encode_hex_data(addr: u16, data: &[u8]) -> String {
    let count = data.len() as u8;
    let mut record = format!(":{count:02X}{addr:04X}00");
    for b in data {
        record.push_str(&format!("{b:02X}"));
    }
    record.push_str(&format!("{:02X}", hex_checksum(count, addr, 0x00, data)));
    record
}

fn hex_checksum(count: u8, addr: u16, rec_type: u8, data: &[u8]) -> u8 {
    let sum: u32 = data.iter().map(|b| *b as u32).sum::<u32>()
        + count as u32
        + (addr >> 8) as u32
        + (addr as u32 & 0xFF)
        + rec_type as u32;
    ((!sum + 1) & 0xFF) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs() -> Vec<Run> {
        vec![
            Run {
                pc: 0x00,
                bytes: vec![0xA9, 0x12],
                file: "t.s".into(),
                line: 1,
            },
            Run {
                pc: 0x02,
                bytes: vec![0xEA],
                file: "t.s".into(),
                line: 2,
            },
            // Gap 0x03..0x10: filled in the binary, absent from records.
            Run {
                pc: 0x10,
                bytes: vec![0x00],
                file: "t.s".into(),
                line: 3,
            },
        ]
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
    fn binary_detects_overlap() {
        let rs = vec![
            Run {
                pc: 0,
                bytes: vec![0, 0, 0],
                file: "t".into(),
                line: 1,
            },
            Run {
                pc: 2,
                bytes: vec![0],
                file: "t".into(),
                line: 2,
            },
        ];
        assert!(generate_binary(&rs).is_err());
        assert!(generate_srecord(&rs, "t", 0).is_err());
        assert!(generate_intel_hex(&rs).is_err());
    }

    #[test]
    fn binary_spans_the_emitted_bytes() {
        let at = |pc: u32, bytes: &[u8]| Run {
            pc,
            bytes: bytes.to_vec(),
            file: "t".into(),
            line: 1,
        };
        // Source order is not address order, and the image does not start
        // at address zero.
        let rs = vec![at(0xC004, &[4, 5]), at(0xC000, &[1]), at(0xC001, &[2])];
        assert_eq!(generate_binary(&rs).unwrap(), [1, 2, 0xFF, 0xFF, 4, 5]);
        assert_eq!(generate_binary(&[]).unwrap(), Vec::<u8>::new());
        assert!(generate_binary(&[at(0xFFFF, &[1, 2])]).is_err());
        assert_eq!(generate_binary(&[at(0xFFFF, &[1])]).unwrap(), [1]);
    }

    #[test]
    fn srecord_shape() {
        let s = generate_srecord(&runs(), "mos", 0).unwrap();
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[0].starts_with("S0"));
        assert!(lines[0].contains("6D6F73")); // "mos"
        // The runs at 0x00 and 0x02 are consecutive: one record of 3 bytes.
        assert!(lines[1].starts_with("S1060000"));
        assert!(lines[2].starts_with("S1040010"));
        assert!(lines[3].starts_with("S9030000"));
        // Every record: sum of all bytes (incl. count) is 0 mod 256.
        for l in &lines {
            let hex = &l[2..];
            let sum: u8 = (0..hex.len()).step_by(2).fold(0u8, |a, i| {
                a.wrapping_add(u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            });
            assert_eq!(sum, 0, "bad checksum in {l}");
        }
    }

    #[test]
    fn intel_hex_shape() {
        let h = generate_intel_hex(&runs()).unwrap();
        let lines: Vec<&str> = h.lines().collect();
        // The runs at 0x00 and 0x02 are consecutive: one record of 3 bytes.
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with(":03000000"));
        assert!(lines[2] == ":00000001FF");
        for l in lines.iter().take(2) {
            let hex = &l[1..];
            let sum: u8 = (0..hex.len()).step_by(2).fold(0u8, |a, i| {
                a.wrapping_add(u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            });
            assert_eq!(sum, 0, "bad checksum in {l}");
        }
    }
}
