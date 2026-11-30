use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process;

use clap::Parser;
use mos65xx_asm::decode_source;
use mos65xx_cli::{
    is_dash, parse_address, parse_symbol_file, read_bounded, report, same_file, write_output,
};
use mos65xx_core::Cpu;
use mos65xx_core::opcodes::Widths;
use mos65xx_disasm::disassembler::{Disassembler, address};

/// An image cannot be larger than the address space.
const MAX_IMAGE_BYTES: usize = 0x1_0000;
/// Far more than a symbol file for 65,536 addresses needs.
const MAX_SYMBOL_FILE_BYTES: usize = 16 << 20;
/// Warnings beyond this many are counted, not listed.
const MAX_WARNINGS: usize = 100;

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

    /// Follow the control flow from the interrupt vectors the image holds
    /// and from every --entry; bytes no path reaches are printed as data
    #[arg(long)]
    trace: bool,

    /// Trace from this address (implies --trace). On the 65816 the
    /// register widths there can follow: `$8000:a16:i16`. Repeatable
    #[arg(long = "entry", value_name = "ADDR[:a16][:i16]")]
    entries: Vec<String>,

    /// Treat START-END (inclusive) as data, never as code. Repeatable
    #[arg(long = "data", value_name = "START-END")]
    data: Vec<String>,

    /// Treat START-END as a table of code pointers and trace from each
    /// (implies --trace): two bytes each in the bank of the image, or
    /// three with `:long`. Widths as for --entry. Repeatable
    #[arg(long = "table", value_name = "START-END[:long][:a16][:i16]")]
    tables: Vec<String>,
}

/// An `--entry` value: an address, then `a8`, `a16`, `i8` or `i16` each
/// after a colon. Widths are 8 bits unless stated.
fn parse_entry(text: &str, cpu: Cpu) -> Result<(u32, Widths), String> {
    let (addr, rest) = text.split_once(':').unwrap_or((text, ""));
    let (widths, _) = parse_options(rest, cpu, false)?;
    Ok((parse_address(addr)?, widths))
}

/// A `--table` value: `START-END`, then `long` and widths as for an
/// entry, each after a colon.
fn parse_table(text: &str, cpu: Cpu) -> Result<(u32, u32, bool, Widths), String> {
    let (range, rest) = text.split_once(':').unwrap_or((text, ""));
    let (start, end) = parse_range(range)?;
    let (widths, long) = parse_options(rest, cpu, true)?;
    Ok((start, end, long, widths))
}

fn parse_range(text: &str) -> Result<(u32, u32), String> {
    let (start, end) = text.split_once('-').ok_or("expected START-END")?;
    Ok((parse_address(start)?, parse_address(end)?))
}

/// Colon-separated widths, and `long` where `long_ok`.
fn parse_options(text: &str, cpu: Cpu, long_ok: bool) -> Result<(Widths, bool), String> {
    let mut widths = Widths::default();
    let mut long = false;
    for part in text.split(':').filter(|p| !p.is_empty()) {
        if part == "long" && long_ok {
            long = true;
            continue;
        }
        match part {
            "a8" => widths.a16 = false,
            "a16" => widths.a16 = true,
            "i8" => widths.x16 = false,
            "i16" => widths.x16 = true,
            _ => return Err(format!("unknown option '{part}' (known: a8, a16, i8, i16)")),
        }
        if cpu != Cpu::M65816 {
            return Err(format!("the {cpu} has no register widths to set"));
        }
    }
    Ok((widths, long))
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
    // this run reads, stdin included when a file was redirected into it.
    let inputs: Vec<&PathBuf> = std::iter::once(&args.input).chain(&args.symbols).collect();
    if inputs.iter().filter(|p| is_dash(p)).count() > 1 {
        return Err("stdin (`-`) can be read for one input only".to_string());
    }
    let output = args.output.as_deref().unwrap_or(Path::new("-"));
    if !is_dash(output)
        && let Some(clash) = inputs.iter().find(|p| same_file(p, output))
    {
        return Err(format!(
            "the output '{}' would overwrite the input '{}'",
            output.display(),
            display(clash)
        ));
    }

    let input = display(&args.input);
    let data = read_bounded(&args.input, MAX_IMAGE_BYTES).map_err(|e| format!("{input}: {e}"))?;
    if data.is_empty() {
        return Err(format!("empty input: {input}"));
    }
    let mut dis = Disassembler::new(data, start_addr, cpu).map_err(|e| format!("{input}: {e}"))?;

    for path in &args.symbols {
        let name = display(path);
        let text = read_bounded(path, MAX_SYMBOL_FILE_BYTES)
            .and_then(decode_source)
            .map_err(|e| format!("{name}: {e}"))?;
        // Applied as parsed: the entries are never held all at once.
        for entry in parse_symbol_file(&text) {
            let entry = entry.map_err(|bad| {
                format!(
                    "{name}:{}: expected 'address name' or 'name = address', got: {}",
                    bad.line, bad.text
                )
            })?;
            dis.add_label(entry.addr, &entry.name)
                .map_err(|e| format!("{name}:{}: {e}", entry.line))?;
        }
    }

    for text in &args.data {
        let (start, end) = parse_range(text).map_err(|e| format!("--data {text}: {e}"))?;
        dis.add_data(start, end)
            .map_err(|e| format!("--data {text}: {e}"))?;
    }
    if args.trace || !args.entries.is_empty() || !args.tables.is_empty() {
        // Given entries first, then tables, then vectors: where paths
        // disagree, the first one wins.
        for text in &args.entries {
            let (addr, widths) =
                parse_entry(text, cpu).map_err(|e| format!("--entry {text}: {e}"))?;
            dis.add_entry(addr, widths)
                .map_err(|e| format!("--entry {text}: {e}"))?;
        }
        let mut from_tables = 0;
        for text in &args.tables {
            let (start, end, long, widths) =
                parse_table(text, cpu).map_err(|e| format!("--table {text}: {e}"))?;
            let added = dis
                .add_table(start, end, long, widths)
                .map_err(|e| format!("--table {text}: {e}"))?;
            if added == 0 {
                report(format_args!(
                    "warning: --table {text}: no pointer leads into the image"
                ));
            }
            from_tables += added;
        }
        if dis.trace_vectors().is_empty() && args.entries.is_empty() && from_tables == 0 {
            return Err(
                "--trace: the image holds no interrupt vector to start from; give --entry"
                    .to_string(),
            );
        }
        let warnings = dis.warnings();
        for warning in warnings.iter().take(MAX_WARNINGS) {
            report(format_args!("warning: {warning}"));
        }
        if warnings.len() > MAX_WARNINGS {
            report(format_args!(
                "warning: {} more warnings are not listed",
                warnings.len() - MAX_WARNINGS
            ));
        }
    }

    // The whole text is made before anything is written, and written so
    // that a failure leaves an existing output file as it was.
    let text = if args.source {
        dis.source()
    } else {
        let mut out = String::new();
        let lines = dis.disassemble();
        // A name that falls on no line still appears in operands; say
        // where it points.
        for (addr, name) in dis.unplaced_labels(&lines) {
            let _ = writeln!(out, "{name} = {}", address(addr));
        }
        for line in &lines {
            if let Some(label) = &line.label {
                let _ = writeln!(out, "{label}:");
            }
            // Four hex digits, or six in a bank other than zero.
            let at = &address(line.address)[1..];
            if args.raw {
                let hex: String = line.raw_bytes.iter().map(|b| format!(" {b:02x}")).collect();
                let _ = writeln!(out, "{at}:{hex}  {}", line.text);
            } else {
                let _ = writeln!(out, "{at}:  {}", line.text);
            }
        }
        out
    };
    write_output(output, text.as_bytes())
}

fn main() {
    let args = Args::parse();

    if let Err(e) = run(args) {
        report(format_args!("error: {e}"));
        process::exit(1);
    }
}
