use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process;

use clap::{Parser, ValueEnum};
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::{generate_binary, generate_intel_hex, generate_srecord};
use mos65xx_core::Cpu;
use mos65xx_core::errors::Severity;
use mos65xx_core::utils::parse_number;

#[derive(Parser, Debug)]
#[command(name = "mos65xx-asm", version)]
#[command(about = "MOS 65xx family assembler", long_about = None)]
struct Args {
    /// Input assembly source file (use `-` to read from stdin)
    input: PathBuf,

    /// Output file (use `-` for stdout; default: input with
    /// .bin/.srec/.hex extension)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "binary")]
    format: OutputFormatArg,

    /// Initial location counter ($hex, 0xhex or decimal); an `.org` in the
    /// source overrides it
    #[arg(long, default_value = "0")]
    origin: String,

    /// CPU target (6502/6507/6510, 65c02/w65c02/65sc02, 6502x); a `.setcpu`
    /// directive in the source overrides it
    #[arg(short, long, default_value = "6502")]
    cpu: String,

    /// Add a directory to the INCLUDE search path (repeatable)
    #[arg(short = 'I', long = "include", value_name = "DIR")]
    include_paths: Vec<PathBuf>,

    /// Export symbol table to file
    #[arg(long)]
    sym: Option<PathBuf>,

    /// Treat warnings as errors: any warning fails the run and no output
    /// is written
    #[arg(long = "Werror")]
    werror: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputFormatArg {
    Binary,
    Srecord,
    IntelHex,
}

/// Parses `--origin`. 65xx addresses are 16-bit, so the value must fit.
fn parse_origin(s: &str) -> Result<u32, String> {
    match parse_number(s) {
        Ok(v @ 0..=0xFFFF) => Ok(v as u32),
        Ok(v) => Err(format!("origin {v} does not fit in 16 bits")),
        Err(e) => Err(format!("invalid origin '{s}': {e}")),
    }
}

/// `-` means stdin/stdout, as documented in the README. Everything else is a
/// filesystem path — including `./-`, which is the escape hatch for a file
/// literally named `-`.
fn is_dash(p: &Path) -> bool {
    p.as_os_str() == "-"
}

/// Writes output to a file, or to stdout when the path is `-`.
fn write_output(path: &Path, data: &[u8]) -> Result<(), String> {
    if !is_dash(path) {
        return fs::write(path, data)
            .map_err(|e| format!("cannot write '{}': {}", path.display(), e));
    }
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(data).and_then(|()| stdout.flush()) {
        // The reader closed the pipe (`| xxd | head`): cut short on
        // purpose, not an error.
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(|e| format!("cannot write to stdout: {e}")),
    }
}

fn output_display(path: &Path) -> String {
    if is_dash(path) {
        "<stdout>".to_string()
    } else {
        path.display().to_string()
    }
}

fn run(args: Args) -> Result<(), String> {
    let cpu = Cpu::parse(&args.cpu)
        .ok_or_else(|| format!("unknown CPU '{}' (known: 6502, 65c02, 6502x)", args.cpu))?;
    let origin = parse_origin(&args.origin)?;
    let reading_stdin = is_dash(&args.input);
    let input_name = if reading_stdin {
        "<stdin>".to_string()
    } else {
        args.input.to_string_lossy().to_string()
    };

    let source = if reading_stdin {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("{input_name}: cannot read: {e}"))?;
        buf
    } else {
        fs::read_to_string(&args.input).map_err(|e| format!("{input_name}: cannot read: {e}"))?
    };

    let mut asm = Assembler::new(cpu, origin);
    for dir in &args.include_paths {
        asm.include_paths.push(dir.clone());
    }
    if !reading_stdin {
        asm.source_root = args.input.parent().map(Path::to_path_buf);
    }

    let _ = asm.assemble(&input_name, &source);
    for diag in &asm.diags {
        eprintln!("{diag}");
    }
    let errors = asm
        .diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warnings = asm
        .diags
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();
    if errors > 0 {
        return Err(format!(
            "{input_name}: {errors} error(s), {warnings} warning(s), no output written"
        ));
    }
    if args.werror && warnings > 0 {
        return Err(format!(
            "{input_name}: {warnings} warning(s) treated as errors (--Werror), no output written"
        ));
    }

    let output_path = match args.output.clone() {
        Some(p) => p,
        None if reading_stdin => {
            return Err(
                "reading source from stdin requires an explicit -o/--output (use `-o -` for stdout)"
                    .to_string(),
            );
        }
        None => {
            let mut p = args.input.clone();
            match args.format {
                OutputFormatArg::Binary => p.set_extension("bin"),
                OutputFormatArg::Srecord => p.set_extension("srec"),
                OutputFormatArg::IntelHex => p.set_extension("hex"),
            };
            p
        }
    };

    let assembled = &asm.result;
    let Some(start) = assembled
        .runs
        .iter()
        .filter(|r| !r.bytes.is_empty())
        .map(|r| r.pc)
        .min()
    else {
        return Err(format!("{input_name}: no code generated"));
    };
    let output_data = match args.format {
        OutputFormatArg::Binary => {
            generate_binary(&assembled.runs).map_err(|e| format!("binary output: {e}"))?
        }
        OutputFormatArg::Srecord => {
            // The header record names the module: the file name alone, not
            // the path it was found under.
            let module = args.input.file_name().unwrap_or_default().to_string_lossy();
            generate_srecord(&assembled.runs, &module, start)
                .map_err(|e| format!("srecord output: {e}"))?
                .into_bytes()
        }
        OutputFormatArg::IntelHex => generate_intel_hex(&assembled.runs)
            .map_err(|e| format!("intel-hex output: {e}"))?
            .into_bytes(),
    };
    write_output(&output_path, &output_data)?;

    eprintln!(
        "Assembled {} instructions, {} bytes -> {}",
        assembled.instruction_count,
        output_data.len(),
        output_display(&output_path)
    );

    if let Some(sym_path) = &args.sym {
        let mut sym_out = format!("; Symbol table for {input_name}\n\n");
        let mut syms: Vec<_> = assembled.symbols.iter().collect();
        // Case-insensitive order, ties broken by the exact name, so the
        // file is stable across runs.
        syms.sort_by_cached_key(|(name, _)| (name.to_lowercase(), name.to_string()));
        for (name, addr) in syms {
            sym_out.push_str(&format!("{name:<20} = ${addr:04x}\n"));
        }
        fs::write(sym_path, &sym_out)
            .map_err(|e| format!("cannot write symbol table '{}': {}", sym_path.display(), e))?;
        eprintln!("Symbol table written -> {}", sym_path.display());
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
