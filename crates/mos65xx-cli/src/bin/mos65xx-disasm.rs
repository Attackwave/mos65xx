use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process;

use clap::Parser;
use mos65xx_core::Cpu;
use mos65xx_core::tokens::is_ident;
use mos65xx_core::utils::parse_number;
use mos65xx_disasm::disassembler::Disassembler;

#[derive(Parser, Debug)]
#[command(name = "mos65xx-disasm", version)]
#[command(about = "MOS 65xx family disassembler", long_about = None)]
struct Args {
    /// Input binary file to disassemble (use `-` to read from stdin)
    input: PathBuf,

    /// Address of the first byte ($hex, 0xhex or decimal)
    #[arg(short, long, default_value = "0")]
    address: String,

    /// CPU target (6502/6507/6510, 65c02/w65c02/65sc02, 6502x)
    #[arg(short, long, default_value = "6502")]
    cpu: String,

    /// Show raw bytes before each instruction
    #[arg(short = 'r', long, conflicts_with = "source")]
    raw: bool,

    /// Emit assembler source instead of a listing: an .org line, no
    /// address column, instructions indented. Feeding the output back to
    /// mos65xx-asm with the same --cpu reproduces the input byte for byte.
    #[arg(long)]
    source: bool,

    /// Symbol file: one `address name` or `name = address` per line
    /// (`$1000 main`, `0x1000 main` or `4096 main`; blank lines and
    /// `#`/`;` comments are ignored). Repeatable. The names replace
    /// generated labels and are used for branches to those addresses
    #[arg(long = "symbols", value_name = "FILE")]
    symbols: Vec<PathBuf>,
}

/// Parses an address. 65xx addresses are 16-bit, so the value must fit.
fn parse_address(s: &str) -> Result<u32, String> {
    match parse_number(s) {
        Ok(v @ 0..=0xFFFF) => Ok(v as u32),
        Ok(v) => Err(format!("address {v} does not fit in 16 bits")),
        Err(e) => Err(format!("invalid address '{s}': {e}")),
    }
}

/// Parses a symbol file: `address name` or `name = address` per line (the
/// latter is what `mos65xx-asm --sym` writes), blank lines and `#`/`;`
/// comments ignored. A name has to be an identifier the assembler accepts.
/// On failure returns the 1-based line and its text.
fn parse_symbol_file(text: &str) -> Result<Vec<(u32, String)>, (usize, String)> {
    let mut labels = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let parsed = match line.split_once('=') {
            Some((name, addr)) => Some((addr.trim(), name.trim())),
            None => line.split_once(char::is_whitespace),
        }
        .and_then(|(addr, name)| {
            let name = name.trim();
            let addr = parse_address(addr.trim()).ok()?;
            is_ident(name).then(|| (addr, name.to_string()))
        });
        match parsed {
            Some(label) => labels.push(label),
            None => return Err((index + 1, line.to_string())),
        }
    }
    Ok(labels)
}

/// `-` means stdin, as documented in the README. Everything else is a
/// filesystem path — including `./-`, which is the escape hatch for a file
/// literally named `-`.
fn is_stdin_path(p: &Path) -> bool {
    p.as_os_str() == "-"
}

/// Reads the input image, either from stdin (`-`) or from a file. stdin is
/// read as raw bytes, not text: the input is a binary image.
fn read_input(path: &Path) -> Result<Vec<u8>, String> {
    if is_stdin_path(path) {
        let mut data = Vec::new();
        std::io::stdin()
            .read_to_end(&mut data)
            .map_err(|e| format!("cannot read stdin: {}", e))?;
        Ok(data)
    } else {
        fs::read(path).map_err(|e| format!("cannot read '{}': {}", path.display(), e))
    }
}

fn input_display(path: &Path) -> String {
    if is_stdin_path(path) {
        "<stdin>".to_string()
    } else {
        path.display().to_string()
    }
}

fn run(args: Args) -> Result<(), String> {
    let cpu = Cpu::parse(&args.cpu)
        .ok_or_else(|| format!("unknown CPU '{}' (known: 6502, 65c02, 6502x)", args.cpu))?;
    let start_addr = parse_address(&args.address)?;

    let data = read_input(&args.input)?;
    if data.is_empty() {
        return Err(format!("empty input: {}", input_display(&args.input)));
    }
    if start_addr as usize + data.len() > 0x10000 {
        return Err(format!(
            "{} bytes at ${start_addr:04x} do not fit the 64K address space",
            data.len()
        ));
    }

    let mut dis = Disassembler::new(data, start_addr);
    dis.set_cpu(cpu);
    for path in &args.symbols {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
        let labels = parse_symbol_file(&text).map_err(|(line, text)| {
            format!(
                "{}:{}: expected 'address name' or 'name = address', got: {}",
                path.display(),
                line,
                text
            )
        })?;
        for (addr, name) in labels {
            dis.add_label(addr, name);
        }
    }

    let mut out = std::io::stdout().lock();
    let written = (|| -> std::io::Result<()> {
        if args.source {
            out.write_all(dis.source().as_bytes())?;
        }
        for line in dis.disassemble().iter().filter(|_| !args.source) {
            if let Some(label) = &line.label {
                writeln!(out, "{label}:")?;
            }
            if args.raw {
                let hex: String = line.raw_bytes.iter().map(|b| format!(" {b:02x}")).collect();
                writeln!(out, "{:04x}:{hex}  {}", line.address, line.text)?;
            } else {
                writeln!(out, "{:04x}:  {}", line.address, line.text)?;
            }
        }
        out.flush()
    })();
    match written {
        // The reader closed the pipe (`| head`, `| grep -q`): the listing
        // was cut short on purpose, so it is not an error.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        other => other.map_err(|e| format!("cannot write to stdout: {}", e))?,
    }
    Ok(())
}

fn main() {
    let args = Args::parse();

    if let Err(e) = run(args) {
        eprintln!("error: {e}");
        process::exit(1);
    }
}
