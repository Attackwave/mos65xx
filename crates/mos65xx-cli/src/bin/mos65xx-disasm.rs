use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;

use clap::Parser;
use mos65xx_asm::decode_source;
use mos65xx_cli::{is_dash, parse_address, parse_symbol_file, read_bounded, report, same_file};
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::{Disassembler, address};

/// An image cannot be larger than the address space.
const MAX_IMAGE_BYTES: usize = 0x1_0000;
/// Far more than a symbol file for 65,536 addresses needs.
const MAX_SYMBOL_FILE_BYTES: usize = 16 << 20;

#[derive(Parser, Debug)]
#[command(name = "mos65xx-disasm", version)]
#[command(about = "MOS 65xx family disassembler", long_about = None)]
struct Args {
    /// Input binary file to disassemble (use `-` to read from stdin)
    input: PathBuf,

    /// Output file (default, and `-`: stdout)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Address of the first byte ($hex, 0xhex or decimal; with a bank byte
    /// on the 65816)
    #[arg(short, long, default_value = "0")]
    address: String,

    /// CPU target (6502/6507/6510, 65c02/w65c02/65sc02, 6502x, 65816)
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

fn display(path: &Path) -> String {
    if is_dash(path) {
        "<stdin>".to_string()
    } else {
        path.display().to_string()
    }
}

fn run(args: Args) -> Result<(), String> {
    let cpu = Cpu::parse(&args.cpu).ok_or_else(|| {
        format!(
            "unknown CPU '{}' (known: 6502, 65c02, 6502x, 65816)",
            args.cpu
        )
    })?;
    let start_addr = parse_address(&args.address).map_err(|e| format!("--address: {e}"))?;
    // Checked before any input is read: the output must not replace a file
    // this run reads.
    let output = args.output.as_deref().filter(|path| !is_dash(path));
    if let Some(path) = output {
        let inputs = std::iter::once(&args.input).chain(&args.symbols);
        if let Some(clash) = inputs.filter(|p| !is_dash(p)).find(|p| same_file(p, path)) {
            return Err(format!(
                "the output '{}' would overwrite the input '{}'",
                path.display(),
                clash.display()
            ));
        }
    }

    let input = display(&args.input);
    let data = read_bounded(&args.input, MAX_IMAGE_BYTES).map_err(|e| format!("{input}: {e}"))?;
    if data.is_empty() {
        return Err(format!("empty input: {input}"));
    }
    let mut dis = Disassembler::new(data, start_addr, cpu).map_err(|e| format!("{input}: {e}"))?;

    for path in &args.symbols {
        let name = path.display();
        let text = read_bounded(path, MAX_SYMBOL_FILE_BYTES)
            .and_then(decode_source)
            .map_err(|e| format!("{name}: {e}"))?;
        let entries = parse_symbol_file(&text).map_err(|bad| {
            format!(
                "{name}:{}: expected 'address name' or 'name = address', got: {}",
                bad.line, bad.text
            )
        })?;
        for entry in entries {
            dis.add_label(entry.addr, &entry.name)
                .map_err(|e| format!("{name}:{}: {e}", entry.line))?;
        }
    }

    // Opened only now, so that a run that fails above leaves an existing
    // output file as it was.
    let (shown, mut out): (String, Box<dyn Write>) = match output {
        Some(path) => {
            let shown = format!("'{}'", path.display());
            let file = File::create(path).map_err(|e| format!("cannot write {shown}: {e}"))?;
            (shown, Box::new(BufWriter::new(file)))
        }
        None => ("to stdout".to_string(), Box::new(std::io::stdout().lock())),
    };
    let written = (|| -> std::io::Result<()> {
        if args.source {
            return out.write_all(dis.source().as_bytes());
        }
        let lines = dis.disassemble();
        // A name that falls on no line still appears in operands; say
        // where it points.
        for (addr, name) in dis.unplaced_labels(&lines) {
            writeln!(out, "{name} = {}", address(addr))?;
        }
        for line in &lines {
            if let Some(label) = &line.label {
                writeln!(out, "{label}:")?;
            }
            // Four hex digits, or six in a bank other than zero.
            let at = &address(line.address)[1..];
            if args.raw {
                let hex: String = line.raw_bytes.iter().map(|b| format!(" {b:02x}")).collect();
                writeln!(out, "{at}:{hex}  {}", line.text)?;
            } else {
                writeln!(out, "{at}:  {}", line.text)?;
            }
        }
        Ok(())
    })()
    .and_then(|()| out.flush());
    match written {
        // The reader closed the pipe (`| head`, `| grep -q`): the listing
        // was cut short on purpose, so it is not an error.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(|e| format!("cannot write {shown}: {e}")),
    }
}

fn main() {
    let args = Args::parse();

    if let Err(e) = run(args) {
        report(format_args!("error: {e}"));
        process::exit(1);
    }
}
