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
use mos65xx_disasm::disassembler::{DisassembledLine, Disassembler, Error, Findings, address};
use mos65xx_disasm::nes::{Header, Switch};
use mos65xx_disasm::rom::{MAX_ROM_BYTES, Mapping, Rom};

/// An image cannot be larger than the address space.
const MAX_IMAGE_BYTES: usize = 0x1_0000;
/// Far more than a symbol file for 65,536 addresses needs.
const MAX_SYMBOL_FILE_BYTES: usize = 16 << 20;
/// The copier header some ROM dumps start with.
const COPIER_HEADER_BYTES: usize = 512;
/// An iNES file: header, trainer, the largest PRG a ROM may have, and room
/// for the CHR after it, which is not read.
const MAX_NES_FILE_BYTES: usize = 16 << 20;
/// Warnings beyond this many are counted, not listed.
const MAX_WARNINGS: usize = 100;
/// Tables found beyond this many are counted, not listed.
const MAX_NOTES: usize = 200;

#[derive(Parser, Debug)]
#[command(name = "mos65xx-disasm", version)]
#[command(about = "MOS 65xx family disassembler", long_about = None)]
struct Args {
    /// Input binary file to disassemble (use `-` to read from stdin)
    input: PathBuf,

    /// Output file (default, and `-`: stdout)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Address of the first byte ($hex, 0xhex, %binary or decimal; with a
    /// bank byte on the 65816)
    #[arg(short, long, default_value = "0", conflicts_with = "map")]
    address: String,

    /// CPU target (6502/6507/6510, 65c02/w65c02/65sc02, 6502x, 65816;
    /// default 6502, with --map lorom or hirom 65816)
    #[arg(short, long)]
    cpu: Option<String>,

    /// Read the input as a whole cartridge ROM placed by this mapping,
    /// traced across its banks: lorom or hirom (65816; a 512-byte copier
    /// header is skipped), nes (an iNES or NES 2.0 file; its PRG), or auto
    /// to tell from the file. --source writes one file per bank into the
    /// directory -o names
    #[arg(long, value_name = "MAPPING")]
    map: Option<String>,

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

    /// Trace (implies --trace) and follow the tables tracing finds: those
    /// of `jmp (abs,x)` and `jsr (abs,x)`, and those behind calls to
    /// routines that pull their return address and jump through memory.
    /// Each table found is named on stderr as a --table option
    #[arg(long)]
    auto: bool,

    /// Read every call to the routine at ADDR as followed by a table of
    /// code pointers (implies --trace): two bytes each, or three with
    /// `:long`. Repeatable
    #[arg(long = "dispatch", value_name = "ADDR[:long]")]
    dispatchers: Vec<String>,
}

/// What a run disassembles: one image, or a ROM of several.
trait Target {
    fn add_label(&mut self, addr: u32, name: &str) -> Result<(), Error>;
    fn add_data(&mut self, start: u32, end: u32) -> Result<(), Error>;
    fn add_entry(&mut self, addr: u32, widths: Widths) -> Result<(), Error>;
    fn add_table(
        &mut self,
        start: u32,
        end: u32,
        long: bool,
        widths: Widths,
    ) -> Result<usize, Error>;
    fn trace_vectors(&mut self) -> Vec<u32>;
    fn find_tables(&mut self);
    fn add_dispatch(&mut self, addr: u32, long: bool) -> Result<(), Error>;
    fn findings(&self) -> Findings;
}

macro_rules! target {
    ($type:ty) => {
        impl Target for $type {
            fn add_label(&mut self, addr: u32, name: &str) -> Result<(), Error> {
                <$type>::add_label(self, addr, name)
            }
            fn add_data(&mut self, start: u32, end: u32) -> Result<(), Error> {
                <$type>::add_data(self, start, end)
            }
            fn add_entry(&mut self, addr: u32, widths: Widths) -> Result<(), Error> {
                <$type>::add_entry(self, addr, widths)
            }
            fn add_table(
                &mut self,
                start: u32,
                end: u32,
                long: bool,
                widths: Widths,
            ) -> Result<usize, Error> {
                <$type>::add_table(self, start, end, long, widths)
            }
            fn trace_vectors(&mut self) -> Vec<u32> {
                <$type>::trace_vectors(self)
            }
            fn find_tables(&mut self) {
                <$type>::find_tables(self)
            }
            fn add_dispatch(&mut self, addr: u32, long: bool) -> Result<(), Error> {
                <$type>::add_dispatch(self, addr, long)
            }
            fn findings(&self) -> Findings {
                <$type>::findings(self)
            }
        }
    };
}
target!(Disassembler);
target!(Rom);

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

/// The `--map` given: a cartridge, or `auto` to tell from the file.
#[derive(Clone, Copy)]
enum Map {
    Snes(Mapping),
    Nes,
    Auto,
}

fn run(args: Args) -> Result<(), String> {
    let mapping = match args.map.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None => None,
        Some("lorom") => Some(Map::Snes(Mapping::LoRom)),
        Some("hirom") => Some(Map::Snes(Mapping::HiRom)),
        Some("nes") => Some(Map::Nes),
        Some("auto") => Some(Map::Auto),
        Some(other) => {
            return Err(format!(
                "unknown mapping '{other}' (known: lorom, hirom, nes, auto)"
            ));
        }
    };
    let cpu =
        match args.cpu.as_deref() {
            None => None,
            Some(name) => Some(Cpu::parse(name).ok_or_else(|| {
                format!("unknown CPU '{name}' (known: 6502, 65c02, 6502x, 65816)")
            })?),
        };
    let start_addr = parse_address(&args.address).map_err(|e| format!("--address: {e}"))?;
    // Checked before any input is read: the output must not replace a file
    // this run reads, stdin included when a file was redirected into it.
    let inputs: Vec<&PathBuf> = std::iter::once(&args.input).chain(&args.symbols).collect();
    if inputs.iter().filter(|p| is_dash(p)).count() > 1 {
        return Err("stdin (`-`) can be read for one input only".to_string());
    }
    let output = args.output.as_deref().unwrap_or(Path::new("-"));
    let per_bank = mapping.is_some() && args.source;
    if per_bank && is_dash(output) {
        return Err("--map with --source writes one file per bank: give -o DIRECTORY".to_string());
    }
    let clash = |output: &Path| match inputs
        .iter()
        .find(|p| !is_dash(output) && same_file(p, output))
    {
        Some(input) => Err(format!(
            "the output '{}' would overwrite the input '{}'",
            output.display(),
            display(input)
        )),
        None => Ok(()),
    };
    if !per_bank {
        clash(output)?;
    }

    let input = display(&args.input);
    let limit = match mapping {
        Some(Map::Snes(_)) => MAX_ROM_BYTES + COPIER_HEADER_BYTES,
        Some(Map::Nes | Map::Auto) => MAX_NES_FILE_BYTES,
        None => MAX_IMAGE_BYTES,
    };
    let mut data = read_bounded(&args.input, limit).map_err(|e| format!("{input}: {e}"))?;
    if data.is_empty() {
        return Err(format!("empty input: {input}"));
    }
    let mapping = match mapping {
        Some(Map::Auto) if data.starts_with(b"NES\x1A") => {
            report(format_args!("note: --map auto: nes"));
            Some(Map::Nes)
        }
        mapping => mapping,
    };
    let cpu = match (mapping, cpu) {
        (None, cpu) => cpu.unwrap_or(Cpu::M6502),
        (Some(Map::Nes), Some(Cpu::M65816)) => {
            return Err("--map nes: the NES runs a 6502, not the 65816".to_string());
        }
        (Some(Map::Nes), cpu) => cpu.unwrap_or(Cpu::M6502),
        (Some(_), None | Some(Cpu::M65816)) => Cpu::M65816,
        (Some(_), Some(cpu)) => {
            return Err(format!(
                "--map: a LoROM or HiROM is for the 65816, not the {cpu}"
            ));
        }
    };
    let mut subject = match mapping {
        Some(Map::Nes) => {
            let header = Header::parse(&data).map_err(|e| format!("{input}: {e}"))?;
            let board = header.board().map_err(|e| format!("{input}: {e}"))?;
            report(format_args!(
                "note: iNES mapper {}, {}K PRG{}",
                header.mapper,
                header.prg.len() >> 10,
                if header.archaic {
                    "; bytes 7-15 of the header are not iNES fields, so byte 6 alone gives \
                     the mapper"
                } else {
                    ""
                }
            ));
            let mut rom =
                Rom::nes(&data[header.prg], board, cpu).map_err(|e| format!("{input}: {e}"))?;
            if let Some(switch) = Switch::of_mapper(header.mapper) {
                rom.switch_banks(switch);
            }
            Subject::Rom(rom)
        }
        Some(mapping) => {
            // A ROM is a multiple of 1K; a copier puts 512 bytes before it.
            if data.len() % 1024 == COPIER_HEADER_BYTES {
                data.drain(..COPIER_HEADER_BYTES);
            }
            let mapping = match mapping {
                Map::Snes(mapping) => mapping,
                _ => {
                    let mapping = Mapping::detect(&data).ok_or_else(|| {
                        format!(
                            "{input}: --map auto: the internal header does not tell LoROM from \
                             HiROM; give --map lorom or --map hirom"
                        )
                    })?;
                    let name = match mapping {
                        Mapping::LoRom => "lorom",
                        Mapping::HiRom => "hirom",
                    };
                    report(format_args!("note: --map auto: {name}"));
                    mapping
                }
            };
            Subject::Rom(Rom::new(&data, mapping).map_err(|e| format!("{input}: {e}"))?)
        }
        None => Subject::Image(
            Disassembler::new(data, start_addr, cpu).map_err(|e| format!("{input}: {e}"))?,
        ),
    };
    let target: &mut dyn Target = match &mut subject {
        Subject::Image(image) => image,
        Subject::Rom(rom) => rom,
    };
    configure(target, &args, cpu)?;

    // The whole text is made before anything is written, and written so
    // that a failure leaves an existing output file as it was.
    match &subject {
        Subject::Rom(rom) if per_bank => {
            let names: Vec<PathBuf> = rom
                .origins()
                .iter()
                .map(|origin| output.join(format!("bank_{:02x}.s", origin >> 16)))
                .collect();
            for name in &names {
                clash(name)?;
            }
            // The banks of another ROM left in the directory would be
            // assembled along with these.
            let stale = std::fs::read_dir(output)
                .into_iter()
                .flatten()
                .flatten()
                .find(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    name.starts_with("bank_")
                        && name.ends_with(".s")
                        && !names.contains(&entry.path())
                });
            if let Some(entry) = stale {
                return Err(format!(
                    "{}: holds {}, which this ROM has no bank for; remove it or give another directory",
                    output.display(),
                    entry.file_name().to_string_lossy()
                ));
            }
            std::fs::create_dir_all(output)
                .map_err(|e| format!("{}: cannot create: {e}", output.display()))?;
            for (name, source) in names.iter().zip(rom.sources()) {
                write_output(name, source.as_bytes())?;
            }
            Ok(())
        }
        Subject::Rom(rom) => {
            let lines = rom.disassemble();
            let unplaced = rom.unplaced_labels(&lines);
            write_output(output, listing(&lines, &unplaced, args.raw).as_bytes())
        }
        Subject::Image(image) if args.source => write_output(output, image.source().as_bytes()),
        Subject::Image(image) => {
            let lines = image.disassemble();
            // A name that falls on no line still appears in operands; say
            // where it points.
            let unplaced = image.unplaced_labels(&lines);
            write_output(output, listing(&lines, &unplaced, args.raw).as_bytes())
        }
    }
}

/// What a run disassembles.
enum Subject {
    Image(Disassembler),
    Rom(Rom),
}

/// Apply the symbol files, data ranges, entries and tables of `args`, and
/// report what tracing finds questionable.
fn configure(target: &mut dyn Target, args: &Args, cpu: Cpu) -> Result<(), String> {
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
            target
                .add_label(entry.addr, &entry.name)
                .map_err(|e| format!("{name}:{}: {e}", entry.line))?;
        }
    }

    for text in &args.data {
        let (start, end) = parse_range(text).map_err(|e| format!("--data {text}: {e}"))?;
        target
            .add_data(start, end)
            .map_err(|e| format!("--data {text}: {e}"))?;
    }
    let traced = args.trace
        || args.auto
        || !args.entries.is_empty()
        || !args.tables.is_empty()
        || !args.dispatchers.is_empty();
    if !traced {
        return Ok(());
    }
    // Given entries first, then tables, then vectors: where paths
    // disagree, the first one wins.
    for text in &args.entries {
        let (addr, widths) = parse_entry(text, cpu).map_err(|e| format!("--entry {text}: {e}"))?;
        target
            .add_entry(addr, widths)
            .map_err(|e| format!("--entry {text}: {e}"))?;
    }
    let mut from_tables = 0;
    for text in &args.tables {
        let (start, end, long, widths) =
            parse_table(text, cpu).map_err(|e| format!("--table {text}: {e}"))?;
        let added = target
            .add_table(start, end, long, widths)
            .map_err(|e| format!("--table {text}: {e}"))?;
        if added == 0 {
            report(format_args!(
                "warning: --table {text}: no pointer leads into the image"
            ));
        }
        from_tables += added;
    }
    for text in &args.dispatchers {
        let (addr, rest) = text.split_once(':').unwrap_or((text, ""));
        let long = match rest {
            "" => false,
            "long" => true,
            other => {
                return Err(format!(
                    "--dispatch {text}: unknown option '{other}' (known: long)"
                ));
            }
        };
        let addr = parse_address(addr).map_err(|e| format!("--dispatch {text}: {e}"))?;
        target
            .add_dispatch(addr, long)
            .map_err(|e| format!("--dispatch {text}: {e}"))?;
    }
    if args.auto {
        target.find_tables();
    }
    if target.trace_vectors().is_empty() && args.entries.is_empty() && from_tables == 0 {
        return Err(
            "tracing: the image holds no interrupt vector to start from, and no --entry or --table leads into it; give --entry".to_string(),
        );
    }
    let found = target.findings();
    for addr in &found.dispatchers {
        report(format_args!(
            "note: {} pulls its return address and jumps through memory: \
             read as a dispatcher with a table behind each call",
            address(*addr)
        ));
    }
    for table in found.tables.iter().take(MAX_NOTES) {
        report(format_args!(
            "note: --table {}-{}{}{}{} (from {})",
            address(table.start),
            address(table.end),
            if table.long { ":long" } else { "" },
            if table.widths.a16 { ":a16" } else { "" },
            if table.widths.x16 { ":i16" } else { "" },
            address(table.from)
        ));
    }
    if found.tables.len() > MAX_NOTES {
        report(format_args!(
            "note: {} more tables are not listed",
            found.tables.len() - MAX_NOTES
        ));
    }
    let warnings = found.warnings;
    for warning in warnings.iter().take(MAX_WARNINGS) {
        report(format_args!("warning: {warning}"));
    }
    if warnings.len() > MAX_WARNINGS {
        report(format_args!(
            "warning: {} more warnings are not listed",
            warnings.len() - MAX_WARNINGS
        ));
    }
    Ok(())
}

/// The listing of `lines`, after an equate for each name in `unplaced`.
fn listing(lines: &[DisassembledLine], unplaced: &[(u32, &str)], raw: bool) -> String {
    let mut out = String::new();
    for (addr, name) in unplaced {
        let _ = writeln!(out, "{name} = {}", address(*addr));
    }
    for line in lines {
        if let Some(label) = &line.label {
            let _ = writeln!(out, "{label}:");
        }
        // Four hex digits, or six in a bank other than zero.
        let at = &address(line.address)[1..];
        if raw {
            let hex: String = line.raw_bytes.iter().map(|b| format!(" {b:02x}")).collect();
            let _ = writeln!(out, "{at}:{hex}  {}", line.text);
        } else {
            let _ = writeln!(out, "{at}:  {}", line.text);
        }
    }
    out
}

fn main() {
    let args = Args::parse();

    if let Err(e) = run(args) {
        report(format_args!("error: {e}"));
        process::exit(1);
    }
}
