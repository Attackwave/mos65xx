//! Pieces shared by the `mos65xx-asm` and `mos65xx-disasm` binaries:
//! bounded input, path checks, address parsing and the symbol file format.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};

use mos65xx_core::errors::printable;
use mos65xx_core::utils::parse_number;
use mos65xx_disasm::disassembler::{MAX_NAME_LEN, MAX_NAMES, address};

/// `-` means stdin or stdout. Everything else is a filesystem path,
/// including `./-`, the escape hatch for a file literally named `-`.
pub fn is_dash(p: &Path) -> bool {
    p.as_os_str() == "-"
}

/// Print a line to stderr. A closed or full stderr is not worth a panic:
/// the exit code still tells the caller what happened. The message may
/// quote input, so control characters are escaped and its length bounded.
pub fn report(message: impl std::fmt::Display) {
    let line = printable(&message.to_string(), 2000);
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Write `data` to `path`, or to stdout for `-`, so that a run that fails
/// leaves an existing file as it was: a regular file, or a name with no
/// file yet, is written under a new temporary name in the same directory
/// and then renamed into place, with the permissions of the file it
/// replaces. A symbolic link is followed, so the file it names is the one
/// replaced. A file with more than one name, a device (`/dev/null`) and a
/// name under `/dev` or `/proc` are written directly. A closed pipe on
/// stdout is not an error: the reader stopped on purpose (`| head`).
pub fn write_output(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::ErrorKind;
    let shown = || format!("'{}'", path.display());
    let fail = |e: std::io::Error| format!("cannot write {}: {e}", shown());
    if is_dash(path) {
        let mut stdout = std::io::stdout().lock();
        return match stdout.write_all(data).and_then(|()| stdout.flush()) {
            Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
            other => other.map_err(|e| format!("cannot write to stdout: {e}")),
        };
    }
    let direct = |target: &Path| fs::write(target, data).map_err(fail);
    if path.starts_with("/dev") || path.starts_with("/proc") {
        return direct(path);
    }
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => match fs::canonicalize(path) {
            Ok(target) => target,
            // A link to nothing yet: writing through it creates the file.
            Err(_) => return direct(path),
        },
        _ => path.to_path_buf(),
    };
    let existing = match fs::metadata(&target) {
        Ok(meta) if meta.is_file() => Some(meta),
        Ok(_) => return direct(&target),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(fail(e)),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if existing.as_ref().is_some_and(|meta| meta.nlink() > 1) {
            return direct(&target);
        }
    }
    let name = target
        .file_name()
        .ok_or_else(|| format!("cannot write {}: not a file name", shown()))?;
    // A new name each time: whatever already lies there, a link planted
    // by someone else among them, is never opened.
    let (temp, mut file) = (0..100)
        .find_map(|n| {
            let mut temp_name = std::ffi::OsString::from(".");
            temp_name.push(name);
            temp_name.push(format!(".{}.{n}.tmp", std::process::id()));
            let temp = target.with_file_name(temp_name);
            let opened = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp);
            match opened {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => None,
                opened => Some(opened.map(|file| (temp, file))),
            }
        })
        .ok_or_else(|| format!("cannot write {}: no free temporary name", shown()))?
        .map_err(fail)?;
    let written = file
        .write_all(data)
        .and_then(|()| match &existing {
            Some(meta) => fs::set_permissions(&temp, meta.permissions()),
            None => Ok(()),
        })
        .and_then(|()| {
            drop(file);
            fs::rename(&temp, &target)
        });
    written.map_err(|e| {
        let _ = fs::remove_file(&temp);
        fail(e)
    })
}

/// Parse an address: `$hex`, `0xhex` or decimal, up to the 24 bits of the
/// 65816. Whether the CPU level at hand has the address is for the caller
/// to check.
pub fn parse_address(s: &str) -> Result<u32, String> {
    match parse_number(s) {
        Ok(v) => u32::try_from(v)
            .ok()
            .filter(|v| *v <= 0xFF_FFFF)
            .ok_or_else(|| format!("address {v} does not fit in 24 bits")),
        Err(e) => Err(format!("invalid address '{s}': {e}")),
    }
}

/// Read a file, or stdin for `-`, that may hold at most `limit` bytes.
/// Nothing beyond the limit is read, so an endless input cannot exhaust
/// memory.
pub fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let read = if is_dash(path) {
        std::io::stdin()
            .lock()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
    } else {
        fs::File::open(path).and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes))
    };
    read.map_err(|e| format!("cannot read: {e}"))?;
    if bytes.len() > limit {
        return Err(format!("larger than the limit of {limit} bytes"));
    }
    Ok(bytes)
}

/// The path a file has or would have, with links and `.`/`..` resolved as
/// far as the file system allows.
fn resolved(p: &Path) -> PathBuf {
    if let Ok(path) = fs::canonicalize(p) {
        return path;
    }
    let parent = p.parent().filter(|d| !d.as_os_str().is_empty());
    match (
        fs::canonicalize(parent.unwrap_or(Path::new("."))),
        p.file_name(),
    ) {
        (Ok(dir), Some(name)) => dir.join(name),
        _ => p.to_path_buf(),
    }
}

/// Whether two paths name the same file, existing or not. `-` stands for
/// stdin, which is a file too when the shell redirected one into it.
///
/// Two files that exist are compared by identity where the platform tells
/// it, which also sees through hard links; elsewhere, and for a file that
/// does not exist yet, the resolved paths decide.
pub fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;
        // Stdin is asked through the open descriptor itself: `/dev/stdin`
        // names the redirected file on Linux, but not on every system.
        let identity = |p: &Path| {
            let meta = if is_dash(p) {
                let fd = std::io::stdin().as_fd().try_clone_to_owned().ok()?;
                fs::File::from(fd).metadata().ok()?
            } else {
                fs::metadata(p).ok()?
            };
            Some((meta.dev(), meta.ino()))
        };
        if let (Some(a), Some(b)) = (identity(a), identity(b)) {
            return a == b;
        }
    }
    !is_dash(a) && !is_dash(b) && resolved(a) == resolved(b)
}

/// Render a symbol table as a symbol file: one `name = $address` line per
/// symbol whose value is an address, sorted by name. An address is a
/// value up to `max_address`, the highest address of the CPU level the
/// program was assembled for. Equates that are not addresses and local
/// labels, whose names no other source can use, are listed as comments,
/// so that the file stays valid input for `mos65xx-disasm --symbols` at
/// that level.
///
/// The file is kept within what the disassembler reads: a name longer
/// than it accepts is written as a comment too, and after
/// [`MAX_NAMES`] lines the rest are counted in a closing comment instead.
pub fn symbol_table(symbols: &HashMap<String, i64>, title: &str, max_address: u32) -> String {
    let mut names: Vec<&String> = symbols.keys().collect();
    // Case-insensitive order, ties broken by the exact name, so the file
    // is stable across runs.
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.to_string()));
    // The title is a file name and may contain anything; it has to stay
    // on its comment line.
    let title = title.replace(['\n', '\r'], " ");
    let mut out = format!("; Symbol table for {title}\n\n");
    let omitted = names.len().saturating_sub(MAX_NAMES);
    for name in names.into_iter().take(MAX_NAMES) {
        let value = symbols[name];
        let addr = u32::try_from(value).ok().filter(|a| *a <= max_address);
        if name.len() > MAX_NAME_LEN {
            let short: String = name.chars().take(MAX_NAME_LEN).collect();
            let _ = writeln!(out, "; {short}… = {value} (name too long for --symbols)");
            continue;
        }
        let _ = match addr {
            Some(addr) if name.contains('@') => {
                writeln!(out, "; {name:<18} = {} (local)", address(addr))
            }
            Some(addr) => writeln!(out, "{name:<20} = {}", address(addr)),
            None => writeln!(out, "; {name:<18} = {value} (not an address)"),
        };
    }
    if omitted > 0 {
        let _ = writeln!(out, "; {omitted} more symbols are not listed");
    }
    out
}

/// One entry of a symbol file, with the 1-based line it stands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolEntry {
    pub line: usize,
    pub addr: u32,
    pub name: String,
}

/// A line of a symbol file that is not an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadLine {
    pub line: usize,
    pub text: String,
}

/// Parse a symbol file: `address name` or `name = address` per line, blank
/// lines and `#`/`;` comments ignored. Whether a name is one the
/// assembler accepts is for the caller to check.
///
/// The entries come one at a time, so that a large file is applied as it
/// is read rather than held twice. A bad line carries at most 200
/// characters of its text.
pub fn parse_symbol_file(text: &str) -> impl Iterator<Item = Result<SymbolEntry, BadLine>> + '_ {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    text.lines().enumerate().filter_map(|(index, raw)| {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            return None;
        }
        let fields = match line.split_once('=') {
            Some((name, addr)) => Some((addr, name)),
            None => line.split_once(char::is_whitespace),
        };
        let entry = fields.and_then(|(addr, name)| {
            let name = name.trim();
            let addr = parse_address(addr.trim()).ok()?;
            (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| SymbolEntry {
                line: index + 1,
                addr,
                name: name.to_string(),
            })
        });
        Some(entry.ok_or_else(|| BadLine {
            line: index + 1,
            text: line.chars().take(200).collect(),
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(parse_address("$c000"), Ok(0xC000));
        assert_eq!(parse_address("0xFFFF"), Ok(0xFFFF));
        assert_eq!(parse_address("1024"), Ok(1024));
        assert_eq!(parse_address("$018000"), Ok(0x01_8000));
        assert_eq!(parse_address("$ffffff"), Ok(0xFF_FFFF));
        for bad in ["", "$1000000", "16777216", "-1", "main", "$"] {
            assert!(parse_address(bad).is_err(), "{bad:?}");
        }
    }

    fn entries(text: &str) -> Vec<(usize, u32, String)> {
        parse_symbol_file(text)
            .map(|e| e.unwrap())
            .map(|e| (e.line, e.addr, e.name))
            .collect()
    }

    #[test]
    fn symbol_file_forms() {
        let text = "\u{feff}; comment\n# comment\n\n$1000 main\n0x2000\ttable\n1024 start\r\nloop = $c002\n";
        assert_eq!(
            entries(text),
            [
                (4, 0x1000, "main".to_string()),
                (5, 0x2000, "table".to_string()),
                (6, 1024, "start".to_string()),
                (7, 0xC002, "loop".to_string()),
            ]
        );
        for (bad, line) in [
            ("$1000", 1),
            ("\n$1000 two words", 2),
            ("main $1000", 1),
            ("big = $1000000", 1),
            ("= $1000", 1),
            ("name =", 1),
        ] {
            let first_bad = parse_symbol_file(bad).find_map(Result::err).unwrap();
            assert_eq!(first_bad.line, line, "{bad:?}");
        }
    }

    #[test]
    fn symbol_table_is_a_valid_symbol_file() {
        let symbols: HashMap<String, i64> = [
            ("start", 0xC000),
            ("Loop", 0xC002),
            ("BAUD", 115_200),
            ("NEG", -1),
            ("zero", 0),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        // A file name can hold a line break; the title must not.
        let text = symbol_table(&symbols, "t\nmain = $1\r.s", 0xFFFF);
        assert!(
            text.starts_with("; Symbol table for t main = $1 .s\n"),
            "{text}"
        );
        assert!(text.contains("; BAUD"), "{text}");
        assert!(text.contains("; NEG"), "{text}");
        let names: Vec<(u32, String)> = entries(&text)
            .into_iter()
            .map(|(_, addr, name)| (addr, name))
            .collect();
        assert_eq!(
            names,
            [
                (0xC002, "Loop".to_string()),
                (0xC000, "start".to_string()),
                (0, "zero".to_string()),
            ]
        );
    }

    #[test]
    fn same_file_sees_through_spelling() {
        let dir = std::env::temp_dir();
        let name = format!("mos65xx-same-{}", std::process::id());
        assert!(same_file(&dir.join(&name), &dir.join(".").join(&name)));
        assert!(!same_file(&dir.join(&name), &dir.join(format!("{name}x"))));
    }
}
