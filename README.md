# MOS 65xx Family (mos65xx) Assembler & Disassembler

A two-pass assembler and a linear disassembler for the MOS 6502 family of processors, written in Rust. The two are built to agree with each other: the source the disassembler writes assembles back to the image it was given, byte for byte.

## Features

- **CPU levels**: the NMOS `6502` (also 6507, 6510, 8502), the CMOS `65C02` (WDC set, which covers the 65SC02), and `6502X`, the NMOS 6502 with its undocumented opcodes.
- **Two-pass assembler**: pass 1 settles labels and plans every instruction, pass 2 encodes and range-checks every operand. An instruction's length depends only on its addressing mode, so no fixups are needed.
- **Preprocessor**: includes, conditional assembly, macros with parameters, repeat blocks, equates.
- **Output formats**: flat binary, Motorola S-Record (`S0`/`S1`/`S9`), Intel HEX.
- **Round trip**: `mos65xx-disasm --source` followed by `mos65xx-asm` with the same CPU reproduces the input image exactly.
- **Untrusted input**: neither a source file nor an image can make the tools panic, hang, or use memory without bound.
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

The assembler refuses to write its output or its symbol table over the source file. That matters most for the default output name: a source called `game.bin` would otherwise be replaced by its own image.

### Output

The binary image runs from the lowest to the highest address the program writes to. Gaps in between are filled with `$FF`. The load address is not stored in the file. The S-Record and Intel HEX formats carry addresses and contain only the bytes written.

Writing to an address twice is an error, and so is anything beyond `$FFFF`. A source that emits no bytes at all is an error too.

The summary line counts the bytes of the program, not of the file: `Assembled N instructions, M bytes -> path`.

### Diagnostics

Diagnostics go to stderr, one per line, as `file:line: error: message`. A diagnostic raised while a macro is being expanded carries the line of the call and ends in ``(in macro `name`)``. After the diagnostics comes a summary, and the exit code is 1:

```
error: hello.s: 2 error(s), 1 warning(s), no output written
```

Reporting stops after 100 errors, and after 100 warnings further warnings are dropped. On success the exit code is 0.

### Syntax

- A label is an identifier followed by `:`. An identifier starts with a letter or `_` and continues with letters, digits, `_` or `.`. Symbol names are case-sensitive; mnemonics, directives and macro names are not.
- A label whose name starts with `@` is local (see [Local labels](#local-labels)).
- `a` and `equ` are reserved words and cannot be symbols, in any case: `a` names the accumulator, and `equ` defines an equate.
- `;` starts a comment.
- Numbers: `$hex`, `0xhex`, `%binary`, decimal, and `'c'` for the code of one ASCII character. `*` is the address of the current statement.
- Operators, lowest to highest precedence: `+` `-`, then `<<` `>>`, then `*` `/` `%` `&` `|` `^`, then the unary operators `-`, `!` (logical not), `<` (low byte) and `>` (high byte, bits 8 to 15). Parentheses group. Arithmetic is 64-bit, and a result that does not fit is an error. A value is range-checked where it is used.
- The unary operators bind tighter than any other: `#<table+1` is the low byte plus one and can exceed a byte. Write `#<(table+1)` for the low byte of the sum. There are no comparison operators.

### Operands

| Form | Meaning |
|------|---------|
| (none) | Implied, or the accumulator where the instruction has that form (`asl`) |
| `a` | The accumulator |
| `#expr` | Immediate |
| `expr` | Zero-page or absolute address; the target of a branch |
| `expr,x` `expr,y` | Indexed |
| `(expr,x)` | Indexed-indirect; `jmp (expr,x)` on the 65C02 |
| `(expr),y` | Indirect-indexed |
| `(expr)` | Indirect: `jmp (expr)`, and the zero-page form of the 65C02 |
| `expr, expr` | `BBRn`/`BBSn`: zero-page address and branch target |

Blanks around commas and parentheses do not matter. An operand counts as parenthesized only when its opening parenthesis closes at its last character: `lda (2)+(3)` loads from address 5.

### Zero page or absolute

An address operand takes the zero-page form when its value is known and below `$100` at the point of use, and the instruction has such a form. Otherwise it takes the absolute form. This has two consequences:

- A label defined further down in the source is always addressed in absolute form, even if it turns out to lie in the zero page. Define zero-page symbols before their first use. This also holds behind `<` and `>`: `lda <later` addresses the right byte, in absolute form.
- An address below `$100` cannot be forced into the absolute form.

### Branches

A branch reaches 127 bytes forward and 128 back from the instruction that follows it. The program counter wraps at 64K, so a branch near either end of the address space can reach an address at the other end.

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
| `.include "FILE"` | Process another source file in place |
| `.if expr` | Assemble the block if `expr` is not zero |
| `.ifeq` `.ifne` `.ifgt` `.iflt` `.ifge` `.ifle expr` | Assemble the block if `expr` compares with zero as named |
| `.ifdef name`, `.ifndef name` | Assemble the block if the equate `name` exists, or does not |
| `.elseif expr` | Start a further branch, assembled if no branch before it was and `expr` is not zero |
| `.else`, `.endif` / `.endc` | Start the last branch, end the conditional |
| `.macro name [p1, p2, ...]` … `.endmacro` | Define a macro |
| `.rept expr` … `.endr` | Repeat the block |
| `.warn "MSG"`, `.error "MSG"` | Emit a diagnostic |

A label may stand in front of any statement, including `.if`, `.rept` and `.include`. The lines that only structure a block (`.else`, `.endif`, `.endr`, `.macro`, `.endmacro`) take neither a label nor trailing text, and `.elseif` takes no label.

Data values are unsigned and must fit their size: `.byte` takes 0 to 255. Strings are for `.byte` only.

### Conditionals

Of the branches of a conditional, the first whose condition holds is assembled, or the `.else` branch if none does. Every other branch is skipped without being read: nothing in it is parsed, defined or included. The conditions after the one that held are not evaluated either.

### Local labels

A label whose name starts with `@` belongs to the nearest label above it that is not local. That label is its scope, and the name can be used again under the next one:

```
clear:  ldx #0
@loop:  sta $0400,x
        inx
        bne @loop       ; the @loop of clear
        rts
copy:   ldy #0
@loop:  lda ($fb),y
        sta ($fd),y
        iny
        bne @loop       ; the @loop of copy
        rts
```

- A local label is entered in the symbol table as `scope@name` (`clear@loop`), and that name reaches it from another scope. Diagnostics use it too.
- A local label needs a label above it. Before the first label of a source it is an error.
- Only a label opens a scope; an equate does not. A label that a macro or an included file defines opens one like any other.
- An equate cannot be local.
- A macro parameter does not replace the name of a local label in the macro body. An `@name` passed as an argument is looked up where the body uses it.

### Includes

An `.include` is carried out when the line is reached, so it can depend on a condition, and an include guard works:

```
.ifndef DEFS_INC
DEFS_INC = 1
SCREEN = $0400
.endif
```

`.include` looks for the file next to the including file, then relative to the working directory, then in each `-I` directory. `.incbin` looks next to the main source file, then relative to the working directory. Both read regular files only. A block cannot start in one file and end in another.

### Macros

A macro is called by its name, followed by comma-separated arguments. A comma inside parentheses or inside a string does not separate arguments; every other comma does, so `m ($12),y` passes two arguments. An argument may be empty (`m , 2`), and a parameter without an argument is replaced by nothing.

Each argument replaces its parameter wherever the parameter stands in the body as a whole identifier. Strings, character literals, numbers (`$a`, `0xa`), directive names and local labels (`@name`) are left alone. Macro bodies may contain labels, conditionals, includes and other macro calls.

### What is evaluated when

Equates, conditions and repeat counts are evaluated while the source is read, before any label has an address. They can use numbers and equates defined above them. They cannot use labels or `*`. `.ifdef` therefore sees equates only.

Everything else (operands, data values, `.org`, `.ds`) can use labels. `.org` and the count of `.ds` need labels that are defined above them, because they decide the layout.

### Limits

These hold whatever the source contains:

- The location counter cannot pass `$10000`, and a program cannot emit more than 64K bytes.
- A source amounts to at most 1,000,000 lines and 32 MiB of text. That counts its own lines, the lines of every file it includes, and every line a repeat or a macro produces. Each repeat iteration, macro call and include counts as at least one line, and each use of a local label counts the length of its scope's name.
- Conditionals, repeats, macro calls and includes nest at most 64 deep in total; macro calls at most 32 and includes at most 16 among them.
- Parentheses and unary operators in an expression nest at most 64 deep.
- The source file itself, and each file read by `.include`, is read up to the 32 MiB budget and no further; `.incbin` reads at most 64K.

Within these limits the assembler needs less than a gigabyte of memory and a few seconds.

### Not supported

- The character literals `';'` and `','`, which the comment and argument splitting take for a comment and a separator, and `'"'` in a line that also has a comment or a string. Use the numeric code.
- Escapes in strings, and strings containing `"`.
- Anonymous labels (`:`, `:+`, `:-`) and comparison operators.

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

The input is read as raw bytes, from a file or stdin (`-`). An empty input is an error, and so is an image that does not fit between its start address and `$FFFF`. No more than 64K is ever read.

Note the `-o again.bin` in the last line: without it the assembler would name its output `program.bin` and replace the original image.

`-o FILE` writes the listing or the source to a file instead of stdout, byte for byte and independent of how a shell encodes redirected output. An output that names the image or a symbol file the run reads is refused, and the file is created only when the run has succeeded.

### Options

| Option | Description |
|--------|-------------|
| `input` | Binary image to disassemble; `-` reads stdin |
| `-o, --output FILE` | Output file; default and `-`: stdout |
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

One entry per line, either `address name` or `name = address`. Addresses accept `$hex`, `0xhex`, or decimal, up to `$FFFF`. Blank lines and lines starting with `#` or `;` are ignored.

```
$1000 main
0x2000 table
1024 start
```

A name has to be a symbol name the assembler accepts (so neither `a` nor `equ`), and no two addresses can share a name; the file is rejected otherwise, with the line at fault. Naming an address twice is allowed, and the last name wins.

A name is used for the line at its address and for the relative branches to it (`Bxx`, `BRA`, `BBRn`, `BBSn`). The operands of `jmp`, `jsr` and data instructions keep their numeric address. A name that falls on no line, because its address lies outside the image or inside an instruction, is listed at the top as `name = $address`; in `--source` mode that line is the equate that lets references to it assemble. A generated label never takes a name that is given.

`mos65xx-asm --sym` writes this format: one `name = $address` line per symbol whose value is a 16-bit address. Equates with other values and local labels are written as comments, so the file can be passed to `--symbols` as it is. The symbol table is written before the image: a run that cannot write the table does not touch the image.

## Library Usage

```rust
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

let mut asm = Assembler::new(Cpu::M65C02, 0xC000);
asm.assemble("main.s", "    lda #1\n    sta $0200\n").unwrap();
let image = generate_binary(&asm.result.runs).unwrap();

let mut dis = Disassembler::new(image, 0xC000).unwrap();
dis.set_cpu(Cpu::M65C02);
print!("{}", dis.source());
```

`mos65xx-core` owns the CPU levels, the opcode tables and the line tokenizer. `mos65xx-asm` owns the preprocessor, the expression evaluator, the encoder and the output writers. `mos65xx-disasm` owns the decoder and the listing and source generator.

`Assembler::file_access` switches `.include` and `.incbin` off, for assembling a source that must not reach the file system. `Disassembler::new` and `Disassembler::add_label` reject an image or a name that could not be assembled again, so `Disassembler::source` keeps its round-trip promise for every value it can be called on.

## Tests

```sh
cargo test
```

- Unit tests in every crate.
- Opcode listings for five CPU variants in `crates/mos65xx-asm/tests/goldens/`: each `.s` must assemble to its `.ref`. These files come from another project and have their own license; see the `README.md` in that directory.
- `crates/mos65xx-asm/tests/includes.rs`: `.include` and `.incbin` against real files.
- `crates/mos65xx-disasm/tests/roundtrip.rs`: every opcode at every CPU level with operands on the boundaries of the assembler's mode selection, pseudo-random images, and images with given names must survive disassembly and reassembly unchanged, at the same address.
- `crates/mos65xx-cli/tests/cli.rs`: both binaries as processes, with files, pipes and exit codes.

### Fuzzing

Three [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets live in `fuzz/` and need a nightly toolchain:

```sh
cargo +nightly fuzz run assembler_pipeline   # arbitrary source text, file access off
cargo +nightly fuzz run disassemble          # arbitrary images: the lines cover the image
cargo +nightly fuzz run roundtrip            # disassemble with given names, reassemble, compare
```

The fuzzer's default input size is a few kilobytes. Limits that only a larger source can reach, such as nesting depth, are covered by unit tests instead.

## License

MIT, see `LICENSE`. The opcode listings under `crates/mos65xx-asm/tests/goldens/` are third-party files under the zlib license; the notice is in that directory.
