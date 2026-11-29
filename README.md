# MOS 65xx Family (mos65xx) Assembler & Disassembler

A two-pass assembler and a linear disassembler for the MOS 6502 family of processors, written in Rust. The two are built to agree with each other: the source the disassembler writes assembles back to the image it was given, byte for byte.

## Features

- **CPU levels**: the NMOS `6502` (also 6507, 6510, 8502), the CMOS `65C02` (WDC set, which covers the 65SC02), and `6502X`, the NMOS 6502 with its undocumented opcodes.
- **Two-pass assembler**: pass 1 settles labels and plans every instruction, pass 2 encodes and range-checks every operand. An instruction's length depends only on its addressing mode, so no fixups are needed.
- **Preprocessor**: includes, conditional assembly, macros with parameters, repeat blocks, equates.
- **Output formats**: flat binary, Motorola S-Record (`S0`/`S1`/`S9`), Intel HEX.
- **Round trip**: `mos65xx-disasm --source` followed by `mos65xx-asm` with the same CPU reproduces the input image exactly.
- **No dependencies** in the three library crates; the command-line tools add `clap`.

## Building

```sh
cargo build --release
# binaries land in target/release/{mos65xx-asm,mos65xx-disasm}
```

The minimum supported Rust version is 1.88.

## CPU Targets

| Level | Names accepted by `--cpu` and `.setcpu` | Opcodes |
|-------|------------------------------------------|---------|
| 6502 | `6502`, `6507`, `6510`, `8502` | 151 documented |
| 65C02 | `65c02`, `w65c02`, `65sc02` | 212 |
| 6502X | `6502x` | 256 (documented and undocumented) |

The 65C02 level is the WDC W65C02S set: it includes the Rockwell bit instructions (`RMBn`, `SMBn`, `BBRn`, `BBSn`) and `STP`/`WAI`. A 65SC02 has neither group; its programs assemble at this level, and the level accepts more than that chip executes.

The 65C02 and the 6502X level both extend the 6502 level, in incompatible ways: they give different meanings to the opcodes the base set leaves open. Neither contains the other.

Undocumented mnemonics at the 6502X level: `slo`, `rla`, `sre`, `rra`, `sax`, `lax`, `dcp`, `isc`, `anc`, `alr`, `arr`, `axs`, `las`, `tas`, `shx`, `shy`, `sha`, `ane`, `jam`, and `nop` with operands.

## Assembler (mos65xx-asm)

```sh
mos65xx-asm -c 65c02 hello.s -o hello.bin
# Assembled 3 instructions, 8 bytes -> hello.bin

cat hello.s | mos65xx-asm -c 65c02 -o hello.srec -f srecord -
mos65xx-asm -o - - < hello.s        # binary image on stdout
```

### Options

| Option | Description |
|--------|-------------|
| `input` | Assembly source; `-` reads stdin (stdin requires an explicit `-o`) |
| `-o, --output FILE` | Output file; `-` writes stdout. Default: the input with a `.bin`/`.srec`/`.hex` extension |
| `-f, --format FMT` | `binary`, `srecord`, or `intel-hex` (default `binary`) |
| `--origin ADDR` | Initial location counter, `$hex`/`0xhex`/decimal (default `0`); an `.org` in the source overrides it |
| `-c, --cpu NAME` | CPU level (default `6502`); a `.setcpu` directive in the source overrides it |
| `-I, --include DIR` | Add an `.include` search path, repeatable |
| `--sym FILE` | Write the symbol table to FILE |
| `--Werror` | Treat warnings as errors; no output is written |

### Output

The binary image runs from the lowest to the highest address the program writes to. Gaps in between are filled with `$FF`. The load address is not stored in the file. The S-Record and Intel HEX formats carry addresses and contain only the bytes written.

Writing the same address twice is an error in all three formats, and so is anything beyond `$FFFF`.

### Diagnostics

Diagnostics go to stderr, one per line, as `file:line: error: message`. After them comes a summary, and the exit code is 1:

```
error: hello.s: 2 error(s), 1 warning(s), no output written
```

On success the summary is `Assembled N instructions, M bytes -> path` on stderr and the exit code is 0.

### Syntax

- A label is an identifier followed by `:`. An identifier starts with a letter or `_` and continues with letters, digits, `_` or `.`. Symbol names are case-sensitive; mnemonics, directives and macro names are not.
- `;` starts a comment.
- Operands: `#expr` immediate, `expr` zero-page or absolute, `expr,x` / `expr,y` indexed, `(expr,x)` indexed-indirect, `(expr),y` indirect-indexed, `(expr)` indirect, `a` for the accumulator. A branch takes its target address; `BBRn`/`BBSn` take `zp, target`.
- Numbers: `$hex`, `0xhex`, `%binary`, decimal, and `'c'` for the code of one ASCII character. `*` is the address of the current statement.
- Operators, lowest to highest precedence: `+` `-`, then `<<` `>>`, then `*` `/` `%` `&` `|` `^`, then unary `-` and `!` (logical not). Parentheses group. Arithmetic is 64-bit; a result is range-checked where it is used.

### Zero page or absolute

An address operand takes the zero-page form when its value is known and below `$100` at the point of use, and the instruction has such a form. Otherwise it takes the absolute form. This has two consequences:

- A label defined further down in the source is always addressed in absolute form, even if it turns out to lie in the zero page. Define zero-page symbols before their first use.
- An address below `$100` cannot be forced into the absolute form.

### Branches

A branch reaches 127 bytes forward and 128 back from the instruction that follows it. The program counter wraps at 64K, so a branch near either end of the address space can reach the other end.

### Directives

| Directive | Effect |
|-----------|--------|
| `.org expr`, `* = expr` | Set the location counter |
| `.setcpu "NAME"` | Switch CPU level for the rest of the source |
| `name = expr`, `name equ expr` | Define an equate |
| `.byte` / `.dc.b` | Data, one byte per value; a `"string"` emits its bytes |
| `.word` / `.dw` / `.dc.w` | Data, two bytes per value, low byte first |
| `.long` / `.dc.l` | Data, four bytes per value, low byte first |
| `.ds count[, fill]` / `.block` | Emit `count` bytes of `fill` (default 0) |
| `.incbin "FILE"` | Insert a file's bytes |
| `.include "FILE"` | Insert another source file (nesting up to 16 deep) |
| `.if expr` | Assemble the block if `expr` is not zero |
| `.ifeq` `.ifne` `.ifgt` `.iflt` `.ifge` `.ifle expr` | Assemble the block if `expr` compares with zero as named |
| `.ifdef name`, `.ifndef name` | Assemble the block if the equate `name` exists, or does not |
| `.else`, `.endif` / `.endc` | Switch branch, end the conditional |
| `.macro name [p1, p2, ...]` … `.endmacro` | Define a macro |
| `.rept expr` … `.endr` | Repeat the block |
| `.warn "MSG"`, `.error "MSG"` | Emit a diagnostic |

A macro is called by its name, followed by comma-separated arguments. Each argument replaces its parameter wherever the parameter appears as a whole word in the body. A missing argument is replaced by nothing. Macro bodies may contain labels, conditionals and other macro calls.

`.include` looks for the file next to the including file, then relative to the working directory, then in each `-I` directory. `.incbin` looks next to the main source file, then relative to the working directory.

Data values are unsigned and must fit their size: `.byte` takes 0 to 255.

### What is evaluated when

Equates, conditions and repeat counts are evaluated while the source is read, before any label has an address. They can use numbers and equates defined above them. They cannot use labels or `*`. `.ifdef` therefore sees equates only.

Everything else (operands, data values, `.org`, `.ds`) can use labels. `.org` and the count of `.ds` need labels that are defined above them, because they decide the layout.

### Limits

These hold whatever the source contains, so a hostile source cannot exhaust memory or the stack:

- The location counter cannot pass `$10000`, and a program cannot emit more than 64K bytes.
- Includes, macro calls and repeats together expand to at most 1,000,000 lines.
- Macro calls nest at most 32 deep, includes 16, parentheses and unary operators in an expression 64.

### Not supported

- Low-byte and high-byte operators (`<expr`, `>expr`). Use `expr & $ff` and `expr >> 8`.
- The character literals `';'`, `','` and `'"'`, and escapes in strings. Use the numeric code.
- Local or anonymous labels.
- A symbol named `a` as an address operand: a bare `a` is the accumulator.

## Disassembler (mos65xx-disasm)

```sh
mos65xx-disasm --cpu 65c02 -a '$c000' program.bin
# c000:  lda $3456,x
# c003:  sta $12
# ...

mos65xx-disasm --cpu 65c02 -a '$c000' -r program.bin
# c000: bd 56 34  lda $3456,x
# ...

mos65xx-disasm --cpu 65c02 -a '$c000' --source program.bin > program.s
mos65xx-asm -c 65c02 program.s -o again.bin   # identical to program.bin
```

The input is read as raw bytes, from a file or stdin (`-`). An empty input is an error, and so is an image that does not fit between its start address and `$FFFF`.

### Options

| Option | Description |
|--------|-------------|
| `input` | Binary image to disassemble; `-` reads stdin |
| `-a, --address ADDR` | Address of the first byte, `$hex`/`0xhex`/decimal (default `0`) |
| `-c, --cpu NAME` | CPU level (default `6502`) |
| `-r, --raw` | Show the instruction bytes on each line; conflicts with `--source` |
| `--source` | Emit assembler source instead of a listing |
| `--symbols FILE` | Symbol file, repeatable (see below) |

Decoding is linear from the first byte to the last. There is no control-flow tracing, so data between code is decoded as if it were instructions. That is deliberate: the output has to cover every byte, and a linear walk always does.

Branch targets that fall on a decoded line get a generated label (`L0034`). A branch to anywhere else keeps its target as an address.

### Bytes printed as data

A line is printed as `.byte` whenever its instruction form would not assemble back to the same bytes:

- the opcode is not defined at the CPU level, or the image ends in the middle of the instruction;
- the opcode is a second encoding of an instruction that has a preferred one (`$EB` is `sbc #` like `$E9`; `jam` has twelve opcodes);
- the operand is an absolute address below `$100` and the instruction also has a zero-page form, which the assembler would pick for that value.

### Symbol File Format

One entry per line, either `address name` or `name = address` (the latter is what `mos65xx-asm --sym` writes). Addresses accept `$hex`, `0xhex`, or decimal. Names follow the assembler's identifier rule. Blank lines and lines starting with `#` or `;` are ignored. If an address is named more than once, the last name wins.

```
$1000 main
0x2000 table
1024 start
```

A name is used for the line at its address and for branches to it. In `--source` mode, a name that does not fall on a line is defined as an equate at the top, so that references to it still assemble. Reassembly fails if two names are equal or a name collides with a generated label.

## Library Usage

```rust
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

let mut asm = Assembler::new(Cpu::M65C02, 0xC000);
asm.assemble("main.s", "    lda #1\n    sta $0200\n").unwrap();
let image = generate_binary(&asm.result.runs).unwrap();

let mut dis = Disassembler::new(image, 0xC000);
dis.set_cpu(Cpu::M65C02);
print!("{}", dis.source());
```

`mos65xx-core` owns the CPU levels, the opcode tables and the line tokenizer. `mos65xx-asm` owns the preprocessor, the expression evaluator, the encoder and the output writers. `mos65xx-disasm` owns the decoder and the listing and source generator.

## Tests

```sh
cargo test
```

- Unit tests in every crate.
- Opcode listings for five CPU variants in `crates/mos65xx-asm/tests/goldens/`: each `.s` must assemble to its `.ref`. These files come from another project and have their own license; see the `README.md` in that directory.
- Round-trip tests in `crates/mos65xx-disasm/tests/roundtrip.rs`: every opcode at every CPU level with operands on the boundaries of the assembler's mode selection, plus pseudo-random images, must survive disassembly and reassembly unchanged.

### Fuzzing

Three [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets live in `fuzz/` and need a nightly toolchain:

```sh
cargo +nightly fuzz run assembler_pipeline   # arbitrary source text
cargo +nightly fuzz run disassemble          # arbitrary images
cargo +nightly fuzz run roundtrip            # disassemble, reassemble, compare
```

## License

MIT, see `LICENSE`. The opcode listings under `crates/mos65xx-asm/tests/goldens/` are third-party files under the zlib license; the notice is in that directory.
