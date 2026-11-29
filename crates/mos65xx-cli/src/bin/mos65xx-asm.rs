use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process;

use clap::{Parser, ValueEnum};
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::{generate_binary, generate_intel_hex, generate_srecord};
use mos65xx_asm::{MAX_EXPANDED_BYTES, decode_source};
use mos65xx_cli::{is_dash, parse_address, read_bounded, report, same_file, symbol_table};
use mos65xx_core::Cpu;
use mos65xx_core::errors::Severity;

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

    /// Initial location counter ($hex, 0xhex or decimal; with a bank byte
    /// on the 65816); an `.org` in the source overrides it
    #[arg(long, default_value = "0")]
    origin: String,

    /// CPU target (6502/6507/6510, 65c02/w65c02/65sc02, 6502x, 65816); a
    /// `.setcpu` directive in the source overrides it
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

/// Where the output goes, checked against everything it must not replace.
fn output_path(args: &Args) -> Result<PathBuf, String> {
    let reading_stdin = is_dash(&args.input);
    let output = match &args.output {
        Some(p) => p.clone(),
        None if reading_stdin => {
            return Err(
                "reading source from stdin requires an explicit -o/--output (use `-o -` for stdout)"
                    .to_string(),
            );
        }
        None => args.input.with_extension(match args.format {
            OutputFormatArg::Binary => "bin",
            OutputFormatArg::Srecord => "srec",
            OutputFormatArg::IntelHex => "hex",
        }),
    };
    // An assembler that silently replaces its source with the image is a
    // data-loss trap, most easily sprung by the default name.
    if !reading_stdin && !is_dash(&output) && same_file(&args.input, &output) {
        return Err(format!(
            "the output '{}' would overwrite the source; choose another name with -o",
            output.display()
        ));
    }
    if let Some(sym) = &args.sym {
        if is_dash(sym) {
            return Err("--sym takes a file name, not `-`".to_string());
        }
        if !reading_stdin && same_file(&args.input, sym) {
            return Err(format!(
                "the symbol file '{}' would overwrite the source",
                sym.display()
            ));
        }
        if !is_dash(&output) && same_file(&output, sym) {
            return Err(format!(
                "the symbol file and the output are the same file '{}'",
                sym.display()
            ));
        }
    }
    Ok(output)
}

fn run(args: Args) -> Result<(), String> {
    let cpu = Cpu::parse(&args.cpu).ok_or_else(|| {
        format!(
            "unknown CPU '{}' (known: 6502, 65c02, 6502x, 65816)",
            args.cpu
        )
    })?;
    let origin = parse_address(&args.origin).map_err(|e| format!("--origin: {e}"))?;
    if origin > cpu.max_address() {
        return Err(format!("--origin: the {cpu} has no address ${origin:06x}"));
    }
    // Everything about the arguments is settled before any input is read.
    let output_path = output_path(&args)?;
    let reading_stdin = is_dash(&args.input);
    let input_name = if reading_stdin {
        "<stdin>".to_string()
    } else {
        args.input.to_string_lossy().to_string()
    };

    let source = read_bounded(&args.input, MAX_EXPANDED_BYTES)
        .and_then(decode_source)
        .map_err(|e| format!("{input_name}: {e}"))?;

    let mut asm = Assembler::new(cpu, origin);
    asm.include_paths.clone_from(&args.include_paths);
    if !reading_stdin {
        asm.source_root = args.input.parent().map(Path::to_path_buf);
    }

    let _ = asm.assemble(&input_name, &source);
    for diag in &asm.diags {
        report(diag);
    }
    let count = |severity| asm.diags.iter().filter(|d| d.severity == severity).count();
    let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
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

    let assembled = &asm.result;
    let Some(start) = assembled.runs.iter().map(|r| r.pc).min() else {
        return Err(format!("{input_name}: the source emits no bytes"));
    };
    let output_data = match args.format {
        OutputFormatArg::Binary => {
            generate_binary(&assembled.runs).map_err(|e| format!("binary output: {e}"))?
        }
        OutputFormatArg::Srecord => {
            // The header record names the module: the file name alone, not
            // the path it was found under.
            let module = match args.input.file_name() {
                Some(name) if !reading_stdin => name.to_string_lossy().to_string(),
                _ => "stdin".to_string(),
            };
            generate_srecord(&assembled.runs, &module, start)
                .map_err(|e| format!("srecord output: {e}"))?
                .into_bytes()
        }
        OutputFormatArg::IntelHex => generate_intel_hex(&assembled.runs)
            .map_err(|e| format!("intel-hex output: {e}"))?
            .into_bytes(),
    };
    // The image is written last: a run that cannot write its symbol table
    // does not touch the image, so a new image always has its table. The
    // reverse does not hold; a table whose image could not be written
    // stays.
    if let Some(sym_path) = &args.sym {
        let table = symbol_table(&assembled.symbols, &input_name, assembled.cpu.max_address());
        fs::write(sym_path, table)
            .map_err(|e| format!("cannot write symbol table '{}': {}", sym_path.display(), e))?;
    }
    write_output(&output_path, &output_data)?;

    let shown = if is_dash(&output_path) {
        "<stdout>".to_string()
    } else {
        output_path.display().to_string()
    };
    report(format_args!(
        "Assembled {} instructions, {} bytes -> {shown}",
        assembled.instruction_count, assembled.byte_count
    ));
    if let Some(sym_path) = &args.sym {
        report(format_args!(
            "Symbol table written -> {}",
            sym_path.display()
        ));
    }

    Ok(())
}

fn main() {
    let args = Args::parse();

    if let Err(e) = run(args) {
        report(format_args!("error: {e}"));
        process::exit(1);
    }
}
