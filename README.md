# MOS 65xx Family (mos65xx) Assembler & Disassembler

A two-pass assembler and a disassembler that can follow the control flow, for the 65xx family of processors, from the MOS 6502 to the 16-bit 65C816, written in Rust. The two are built to agree with each other: the source the disassembler writes assembles back to the image it was given, byte for byte.

## Features

- **CPU levels**: the NMOS `6502` (also 6507, 6510, 8502), the CMOS `65C02` (WDC set, which covers the 65SC02), `6502X`, the NMOS 6502 with its undocumented opcodes, and the 16-bit `65C816` with its 24-bit addresses.
- **Two-pass assembler**: pass 1 settles labels and plans every instruction, pass 2 encodes and range-checks every operand. An instruction's length is known when it is laid out, so no fixups are needed.
- **Preprocessor**: includes, conditional assembly, macros with parameters, repeat blocks, equates.
- **Output formats**: flat binary, Motorola S-Record (`S0`/`S1`/`S9`, and `S2`/`S8` in a bank above zero), Intel HEX.
- **Round trip**: `mos65xx-disasm --source` followed by `mos65xx-asm` with the same CPU reproduces the input image exactly.
- **Untrusted input**: neither a source file nor an image can make the tools panic, hang, or use memory without bound.
- **No dependencies** in the three library crates; the command-line tools add `clap`.

## Building

```sh
cargo build --release
# binaries land in target/release/{mos65xx-asm,mos65xx-disasm}
```

The minimum supported Rust version is 1.88.

Prebuilt binaries for Linux (x86_64, arm64, static), Windows (x86_64) and macOS (arm64, x86_64) are attached to every [release](https://github.com/Attackwave/mos65xx/releases), with a `SHA256SUMS` file and signed build provenance:

```sh
sha256sum -c SHA256SUMS
gh attestation verify mos65xx-0.8.0-linux-x86_64.tar.gz --repo Attackwave/mos65xx
```

## CPU Targets

| Level | Names accepted by `--cpu` and `.setcpu` | Opcodes |
|-------|------------------------------------------|---------|
| 6502 | `6502`, `mos6502`, `6507`, `6510`, `8502` | 151 documented |
| 65C02 | `65c02`, `w65c02`, `65sc02` | 212 |
| 6502X | `6502x` | 256 (documented and undocumented) |
| 65C816 | `65816`, `65c816`, `w65c816` | 256 |

The 65C02 level is the WDC W65C02S set: it includes the Rockwell bit instructions (`RMBn`, `SMBn`, `BBRn`, `BBSn`) and `STP`/`WAI`. A 65SC02 has neither group; its programs assemble at this level, and the level accepts more than that chip executes.

The 65C02 and the 6502X level both extend the 6502 level, in incompatible ways: they give different meanings to the opcodes the base set leaves open. Neither contains the other.

Undocumented mnemonics at the 6502X level: `slo`, `rla`, `sre`, `rra`, `sax`, `lax`, `dcp`, `isc`, `anc`, `alr`, `arr`, `axs`, `las`, `tas`, `shx`, `shy`, `sha`, `ane`, `jam`, and `nop` with operands.

The 65C816 level is the WDC W65C816S set, which is also the CPU core of the 5A22. It contains the 65C02 level without the Rockwell bit instructions, whose opcodes it uses for new addressing modes. See [The 65C816](#the-65c816) for what is different at this level.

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
| `--origin ADDR` | Initial location counter, `$hex`/`0xhex`/`%binary`/decimal (default `0`), with a bank byte on the 65C816; an `.org` in the source overrides it |
| `-c, --cpu NAME` | CPU level (default `6502`); a `.setcpu` directive in the source overrides it |
| `-I, --include DIR` | Add an `.include` search path, repeatable |
| `--sym FILE` | Write the symbol table to FILE |
| `--Werror` | Treat warnings as errors; no output is written. The only warnings come from `.warn` |
| `--no-file-access` | Refuse `.include` and `.incbin`, for assembling a source from an untrusted origin |

The assembler refuses to write its output or its symbol table over the source file, over a file the source reads with `.include` or `.incbin`, or over a file redirected into stdin. That matters most for the default output name: a source called `game.bin` would otherwise be replaced by its own image. Any other existing file is replaced without asking. Both files are written under a temporary name and renamed into place, so a run that fails leaves an existing file as it was. It keeps the permissions of the file it replaces; a symbolic link keeps pointing where it did and that file is replaced; a file with a second hard link, and a device or a name under `/dev`, is written in place.

`.include` and `.incbin` read any regular file the process can read, and an included file's lines can appear in diagnostics. Use `--no-file-access` for a source you do not trust.

A wrong option or argument is a usage error with exit code 2. A closed pipe on stdout (`-o - | head`) ends the run quietly with exit code 0.

### Output

The binary image runs from the lowest to the highest address the program writes to. Gaps in between are filled with `$FF`. The load address is not stored in the file. The S-Record and Intel HEX formats carry addresses and contain only the bytes written. The start address in the S-Record termination record is the lowest address written.

Writing to an address twice is an error, and so is anything beyond `$FFFF`, or beyond the end of the bank on the 65C816. A source that emits no bytes at all is an error too.

In a bank other than zero the record formats carry 24-bit addresses: the S-Record file uses `S2` and `S8` records, and the Intel HEX file starts with an extended linear address record.

The summary line counts the bytes of the program, not of the file: `Assembled N instructions, M bytes -> path`.

### Diagnostics

Diagnostics go to stderr, one per line, as `file:line: error: message`. A message quotes at most 400 characters, and control characters and marks that change the direction of text are escaped, so source text cannot reach the terminal unchanged. A diagnostic raised while a macro is being expanded carries the line of the call and ends in ``(in macro `name`)``. After the diagnostics comes a summary, and the exit code is 1:

```
error: hello.s: 2 error(s), 1 warning(s), no output written
```

Reporting stops at the 100th error with a notice that counts as the 101st, and the 100th warning is replaced by a notice that further warnings are dropped. On success the exit code is 0.

### Syntax

- A label is an identifier followed by `:`. An identifier starts with a letter or `_` and continues with letters, digits, `_` or `.`. Symbol names are case-sensitive; mnemonics, directives and macro names are not.
- A label whose name starts with `@` is local (see [Local labels](#local-labels)).
- `a` and `equ` are reserved words and cannot be symbols, in any case: `a` names the accumulator, and `equ` defines an equate.
- `;` starts a comment.
- Numbers: `$hex`, `0xhex`, `%binary`, decimal, and `'c'` for the code of one ASCII character. `*` is the address of the current statement.
- Operators, lowest to highest precedence: `+` `-`, then `<<` `>>`, then `*` `/` `%` `&` `|` `^`, then the unary operators `-`, `!` (logical not), `<` (low byte), `>` (high byte, bits 8 to 15) and `^` (bank byte, bits 16 to 23). Parentheses group. Arithmetic is 64-bit, and a result that does not fit is an error. A value is range-checked where it is used.
- The unary operators bind tighter than any other: `#<table+1` is the low byte plus one and can exceed a byte. Write `#<(table+1)` for the low byte of the sum. There are no comparison operators.

### Operands

| Form | Meaning |
|------|---------|
| (none) | Implied, or the accumulator where the instruction has that form (`asl`) |
| `a` | The accumulator |
| `#expr` | Immediate |
| `expr` | Zero-page, absolute or long address; the target of a branch |
| `expr,x` `expr,y` | Indexed |
| `(expr,x)` | Indexed-indirect; `jmp (expr,x)` on the 65C02 |
| `(expr),y` | Indirect-indexed |
| `(expr)` | Indirect: `jmp (expr)`, and the zero-page form of the 65C02 |
| `[expr]` `[expr],y` | Indirect long (65C816); `jml [expr]` |
| `expr,s` `(expr,s),y` | Stack-relative (65C816) |
| `expr, expr` | `BBRn`/`BBSn`: zero-page address and branch target. `MVN`/`MVP`: source bank and destination bank |

Blanks around commas and parentheses do not matter. An operand counts as parenthesized only when its opening parenthesis closes at its last character: `lda (2)+(3)` loads from address 5.

### The size of an address

An address operand takes the zero-page form when its value is known and below `$100` at the point of use, and the instruction has such a form. Otherwise it takes the absolute form. A label defined further down in the source is therefore always addressed in absolute form, even if it turns out to lie in the zero page. Define zero-page symbols before their first use. This also holds behind `<` and `>`: `lda <later` addresses the right byte, in absolute form.

A prefix in front of the expression forces the size instead: `z:` the zero-page form, `a:` the absolute form and, on the 65C816, `f:` the long form. `lda a:$12` is the three-byte instruction.

### Branches

A branch reaches 127 bytes forward and 128 back from the instruction that follows it. The program counter wraps at 64K, so a branch near either end of the address space can reach an address at the other end. On the 65C816 `brl` and `per` reach the whole bank. There a branch target has to be an address of the branch's own bank: write a wrapping target as that address (`bra $01ffff` from `$010000`), not as `*` arithmetic past the bank end, which yields an address of the next bank and is an error.

### Directives

| Directive | Effect |
|-----------|--------|
| `.org expr`, `* = expr` | Set the location counter |
| `.setcpu "NAME"` | Switch CPU level for the rest of the source |
| `name = expr`, `name equ expr` | Define an equate |
| `.byte` / `.dc.b` | Data, one byte per value; a `"string"` emits its bytes |
| `.word` / `.dw` / `.dc.w` | Data, two bytes per value, low byte first |
| `.faraddr` | Data, three bytes per value, low byte first |
| `.long` / `.dc.l` | Data, four bytes per value, low byte first |
| `.a8`, `.a16`, `.i8`, `.i16` | Width of the accumulator and of the index registers (65C816) |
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

A label may stand in front of any statement, including `.if`, `.rept` and `.include`. The lines that only structure a block (`.else`, `.endif`, `.endr`, `.endmacro`) take neither a label nor trailing text, and `.macro` and `.elseif` take no label.

Data values are unsigned and must fit their size: `.byte` takes 0 to 255. Strings are for `.byte` only.

### Conditionals

Of the branches of a conditional, the first whose condition holds is assembled, or the `.else` branch if none does. Every other branch is skipped without being read: nothing in it is parsed, defined or included. The conditions after the one that held are not evaluated either.

### The 65C816

**Register widths.** An immediate operand is as wide as the register it is for: one byte or two for `lda #`, depending on the M flag, and likewise for `ldx #` and the X flag. The assembler cannot see the flags, so the source states them. `.a8` and `.a16` set the width of the accumulator for the lines that follow, `.i8` and `.i16` that of the index registers. Both are 8 bits at the start and after every `.setcpu`. The assembler does not follow `rep` and `sep`:

```
        rep #$30        ; the CPU now has 16-bit registers
        .a16            ; and the assembler is told so
        .i16
        lda #$1234
        sep #$20
        .a8
        lda #$12
```

`rep`, `sep`, `cop` and `wdm` always take one byte. `cop`, `wdm` and `brk` accept their signature byte with or without `#`, and `brk` also stands alone; every other immediate needs its `#`, so `rep $30` is an error rather than `rep #$30`.

**Banks.** An address has 24 bits, of which the top eight are the bank. The location counter carries the bank, which only `.org` (or `--origin`) sets. It cannot pass the end of its bank. All bytes of a program lie in one bank, so an image never exceeds 64K. A label has its full 24-bit address as its value.

**Addresses in the bank of the code.** An address up to `$FFFF` is an address within a bank, whichever the CPU uses. A larger one names its bank:

- In the bank of the instruction it takes the absolute form, with the bank byte dropped. For `jmp`, `jsr` and branches that is exact, because they stay in the program bank. For data it assumes that the data bank register holds the program bank.
- In another bank it takes the long form where the instruction has one (`lda $7e0010`). Where it has none (`stz`, `ldx`, `jsr`), it is an error.
- `f:` forces the long form and `a:` the absolute one, with the bank byte dropped whatever it is.
- A reference to a label further down is laid out in the absolute form, like on the other levels. If the label then lies in another bank, that is an error that names the prefixes.
- The vector of `jmp (expr)` and `jml [expr]` is read from bank zero. It has to be an address up to `$FFFF`.
- A branch target has to lie in the bank of the branch. An address in another bank is an error, however close its number is.

Bank zero has no bank byte to tell it apart: a label there has a value up to `$FFFF`, and such a value means an address in whatever bank the instruction uses. From code in bank 1, `jmp reset` with `reset = $8000` therefore goes to `$018000`, and a branch to it stays in bank 1 as well. Only the long forms reach bank zero from another bank: `jml reset`, `jsl reset`, `lda f:reset`.

A label in a bank above zero does not fit a 16-bit value: `.word label` and `ldx #label` are range errors there. Write `label & $ffff`, or `.faraddr` for the whole address.

`<`, `>` and `^` are operators on a value, here as on the other levels: `lda >$123456` loads from the zero-page address `$34`. They do not select the size of an operand; the prefixes do.

**Other forms.** `jml` is `jmp` with a long target, and `jmp` assembles it as well when the target is in another bank or in brackets. `jml ($1234)` is another spelling of `jml [$1234]`.

`mvn` and `mvp` take the source first and the destination second; the destination is the first operand byte in the encoding. Each operand is a bank byte written with `#` (`mvn #$7e,#$7f`), or an address whose bank is meant (`mvn src,dst` with labels in banks above zero). An operand without `#` and without a bank byte, such as `$7e`, is an error: it would be an address in bank zero, which is rarely what `mvn $7e,$7f` means. Other assemblers read the form without `#` as an address too.

**Compared with ca65.** Text that both accept assembles to the same bytes, with one rule apart: a 24-bit address in the bank of the instruction takes the absolute form here and the long form in ca65 (`lda $018123` at `$018000` is `ad 23 81` here, `af 23 81 01` there). Write `f:` or `a:` where it matters for both.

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

`.include` looks for the file next to the including file, then relative to the working directory, then in each `-I` directory. Lines a macro produces count as lines of the file that called it, so an `.include` in a macro body is looked up from there. `.incbin` looks next to the main source file, then relative to the working directory. Both read regular files only, and each file once, however often or under how many spellings it is named. A block cannot start in one file and end in another.

A macro called like a mnemonic replaces it: after `.macro nop`, every `nop` calls the macro.

### Macros

A macro is called by its name, followed by comma-separated arguments. A comma inside parentheses or inside a string does not separate arguments; every other comma does, so `m ($12),y` passes two arguments. An argument may be empty (`m , 2`), and a parameter without an argument is replaced by nothing.

Each argument replaces its parameter wherever the parameter stands in the body as a whole identifier. Strings, character literals, numbers (`$a`, `0xa`), directive names, local labels (`@name`) and the size prefixes `z:` and `f:` in an operand are left alone. Macro bodies may contain labels, conditionals, includes and other macro calls.

### What is evaluated when

Equates, conditions and repeat counts are evaluated while the source is read, before any label has an address. They can use numbers and equates defined above them. They cannot use labels or `*`. `.ifdef` therefore sees equates only.

Everything else (operands, data values, `.org`, `.ds`) can use labels. `.org` and the count of `.ds` need labels that are defined above them, because they decide the layout.

### Limits

These hold whatever the source contains:

- The location counter cannot pass `$10000`, or the end of its bank on the 65C816, and a program cannot emit more than 64K bytes.
- A source amounts to at most 1,000,000 lines and 32 MiB of text. That counts its own lines, the lines of every file it includes (comments and blank lines too, every time it is included), and every line a repeat or a macro produces. Each repeat iteration, macro call and include counts as at least one line, and each use of a local label counts the length of its scope's name.
- Conditionals, repeats, macro calls and includes nest at most 64 deep in total; macro calls at most 32 and includes at most 16 among them.
- Parentheses and unary operators in an expression nest at most 64 deep.
- The source file itself, and each file read by `.include`, is read up to the 32 MiB budget and no further; `.incbin` reads at most 64K.

Within these limits the assembler needs less than a gigabyte of memory and a few seconds.

### Not supported

- Character literals of the characters that split a line: `';'` and `','`, `'('` and `')'` where they unbalance the parentheses of an argument list, and `'"'`. Use the numeric code.
- Escapes in strings, and strings containing `"`.
- Anonymous labels (`:`, `:+`, `:-`) and comparison operators.
- On the 65C816: following `rep`/`sep` automatically, a declared data bank or direct page, and programs that span more than one bank.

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

The input is read as raw bytes, from a file or stdin (`-`). An empty input is an error, and so is an image that does not fit between its start address and `$FFFF`, the end of its bank on the 65C816. No more than 64K (and one byte to tell that the input is larger) is ever read. Addresses take `$hex`, `0xhex`, `%binary` or decimal.

Note the `-o again.bin` in the last line: without it the assembler would name its output `program.bin` and replace the original image.

`-o FILE` writes the listing or the source to a file instead of stdout, byte for byte and independent of how a shell encodes redirected output. An output that names the image or a symbol file the run reads is refused, a file redirected into stdin included. The output is written under a temporary name and renamed into place, so a run that fails leaves an existing file as it was. It keeps the permissions of the file it replaces; a symbolic link keeps pointing where it did and that file is replaced; a file with a second hard link, and a device or a name under `/dev`, is written in place. Stdin (`-`) can stand for one input only.

### Options

| Option | Description |
|--------|-------------|
| `input` | Binary image to disassemble; `-` reads stdin |
| `-o, --output FILE` | Output file; default and `-`: stdout |
| `-a, --address ADDR` | Address of the first byte, `$hex`/`0xhex`/`%binary`/decimal (default `0`); with a bank byte on the 65C816 |
| `-c, --cpu NAME` | CPU level (default `6502`; with `--map lorom\|hirom` `65816`, the only level it takes; with `--map nes` any but `65816`) |
| `-r, --raw` | Show the instruction bytes on each line; conflicts with `--source` |
| `--source` | Emit assembler source instead of a listing |
| `--symbols FILE` | Symbol file, repeatable (see below) |
| `--trace` | Follow the control flow from the interrupt vectors and every `--entry` (see below) |
| `--entry ADDR[:a16][:i16]` | Trace from this address, repeatable; implies `--trace`. On the 65C816 the register widths there can follow (`a8`, `a16`, `i8`, `i16`; 8 bits unless stated) |
| `--data START-END` | Treat the inclusive range as data, repeatable; in either mode |
| `--table START-END[:long][:a16][:i16]` | Treat the inclusive range as a table of code pointers and trace from each, repeatable; implies `--trace` |
| `--auto` | Trace and follow the tables tracing finds itself (see below); implies `--trace` |
| `--dispatch ADDR[:long]` | Read every call to the routine at `ADDR` as followed by a table of code pointers, repeatable; implies `--trace` |
| `--map lorom\|hirom\|nes\|auto` | Read the input as a whole cartridge ROM: a 65C816 one, or the PRG of an iNES file; `auto` tells from the file; conflicts with `-a` (see below) |

### Linear and tracing mode

By default decoding is linear from the first byte to the last, so data between code is decoded as if it were instructions. Ranges given with `--data` are printed as data instead.

With `--trace`, `--entry`, `--table`, `--auto` or `--dispatch` the disassembler follows the control flow instead. It starts at every `--entry`, at the pointers of every `--table` and at the interrupt vectors the image holds (`$FFFA`–`$FFFF`; on the 65C816 also the native vectors from `$FFE4`, all in bank zero, with 8-bit registers), and goes on through branches, `jmp`, `jsr`, `jsl` and `jml` to targets in the image and after every instruction that can go on. A path ends at `rts`, `rti`, `rtl`, `brk`, `stp`, `jam` and every jump through memory. Every byte no path reaches is printed as `.byte` data, eight to a line. Entries and targets get a generated label.

```sh
mos65xx-disasm -c 65816 -a '$008000' --trace --source bank00.bin > bank00.s
mos65xx-disasm -c 65816 -a '$018000' --entry '$018000:a16:i16' --data '$01c000-$01ffff' bank01.bin
```

What tracing cannot see stays data, and needs an `--entry` or a `--table` to become code:

- targets of jumps through memory: `jmp ($1234)`, `jmp ($1234,x)`, jump tables, an address pushed for `rts` or `rtl`;
- code behind data that a called routine skips on return (`jsr print` followed by its text): there the path runs on into the data, which `--data` prevents;
- code entered only from another image, such as another bank, unless the whole ROM is read with `--map`; on the NES, a bank that is switched in at run time.

`--auto` finds the most common of these tables itself (see below).

A table of code pointers, as a dispatcher reads it for `jmp ($1234,x)` or behind a call, is given with `--table START-END`. Its pointers are two bytes each, low byte first, an address in the bank of the image; with `:long` they are three bytes and carry their own bank. The range is printed as data and every pointer into the image becomes an entry, with the widths given as for `--entry`. A table without any such pointer gets a warning. A table behind a call is still where the path after the call runs into, which the warning for marked data then reports; `--dispatch` avoids that.

`--auto` lets tracing find such tables itself, while it runs:

- `jmp (abs,x)` and `jsr (abs,x)` (65C02, 65C816) read their table from `abs`, with two-byte pointers in the bank of the code.
- A routine that pulls more than it pushed, and so the return address of its call, and then leaves through a jump through memory (`jmp (abs)`, `jmp (abs,x)`, `jml [abs]`) within its first 32 instructions is taken for a dispatcher: the bytes behind every call to it are its table, not code. Its pointers are three bytes when its loads through a pointer with `y` read more than two bytes, two when they read fewer; where it reads none that way, the size whose pointers cover more bytes wins, two on a tie. `--dispatch ADDR[:long]` names a dispatcher this misses, or fixes the size.
- An `rts` right after `lda hi,x; pha; lda lo,x; pha` (or with `y`), 8-bit accumulator, returns through a table of pointers one less than their targets. When `hi` is `lo + 1`, the pointers are two-byte words; otherwise the low bytes and the high bytes are two tables of their own, and the low bytes end at the high bytes or the other way round. Such a table is not named on stderr, since `--table` cannot give it.
- On the 65816, an `rts` right after `pea addr` goes to `addr + 1`; with `pea back` right before that, it is a call that returns to `back + 1`. Both are traced with the register widths at the `rts`.

A found table runs from its start up to the first pointer that lies in code, in marked data, outside the bank or where an earlier one leads, or that leads into the table, outside the image, into the middle of an instruction, or to `brk`, `cop`, `wdm`, `stp` or `jam`; at most 256 pointers. Its targets are traced with the register widths of the path that found it, and its bytes become data. stderr names each found dispatcher and each table as the `--table` option that gives it, register widths included, so a run can be checked and pinned down; past the first 200 tables it only counts the rest. Where a table runs on into bytes that are not pointers, their targets are traced as code; the overlap and data warnings of other paths there are the sign of it. A table that only a pointer in RAM, an index other than zero at the start, or code made at run time leads to stays unknown.

Where paths disagree, the first one wins and the other gets a warning on stderr: a path into the middle of an instruction or into marked data, an opcode the CPU level does not define, or on the 65C816 an instruction reached with other register widths than it was decoded with. At most 100 warnings are listed; the rest are counted. Entries are followed first, then tables, then vectors, so an `--entry` with explicit widths wins over a path from a vector.

On the 65C816 the register widths travel along each path from those of its entry, through `rep` and `sep`, and `plp` restores those of the `php` before it on the path. The path after a `jsr` or `jsl` goes on once the routine is traced, with the widths all its `rts` and `rtl` leave, followed through the calls the routine makes in turn. Where the returns disagree, or a `plp` pulls what the routine did not push, the path goes on with the widths of the call, and the call gets a warning. A routine that calls itself is assumed not to change its widths through that call, and `rti` and `xce` are not followed.

Branch targets that fall on a decoded line or at the start of data get a generated label (`L0034`). A branch to anywhere else keeps its target as an address.

### The 65C816

An image is one bank: give its address with the bank byte (`-a '$018000'`), and addresses in a bank above zero are printed with it, six digits; in bank zero they have four. A whole cartridge ROM is read with `--map` (see below).

The length of an immediate operand depends on register widths that only the running program knows. In linear mode the disassembler assumes 8-bit registers at the first byte and follows every `rep` and `sep` in the order of the image, not in the order of execution. Where code is entered with other widths than the lines above it left, the instructions there are decoded wrongly until the decoding falls back into step; the listing shows this as implausible instructions, and nothing marks it. Tracing mode follows the widths along the paths instead and warns where they disagree (see above). In `--source` mode the assumed widths are written out as `.a8`/`.a16`/`.i8`/`.i16` wherever they change, so the source still assembles back to the image.

### Cartridge ROMs

`--map lorom` or `--map hirom` reads the input as a whole 65C816 cartridge ROM of up to 4 MiB. A 512-byte copier header, recognizable by a size of 512 more than a multiple of 1K, is skipped. `--map auto` takes a file that starts with the iNES signature for an NES ROM (see [NES ROMs](#nes-roms)); otherwise it reads the mapping from the internal header at `$7FC0` (LoROM) or `$FFC0` (HiROM) of the ROM, and names it on stderr: a candidate counts its map mode, a checksum that matches its complement and the ROM, a size byte that fits, and a printable title, and is out where its reset vector points below `$8000`. A ROM hack with a stale checksum is still told by the rest, and where only one candidate has a reset vector into the ROM area, it still needs its map mode, the checksum pair, or a fitting size and a title: arbitrary data has such a vector as often as not. Where neither wins clearly, the run fails and asks for the mapping. Coprocessor games (SuperFX, SA-1) and Satellaview dumps are read as plain LoROM or HiROM at best; code that runs on a coprocessor is not 65C816 code. The mapping cuts the ROM into the pieces the cartridge places in the address space:

| Mapping | Pieces | Mirrors that reach them |
|---------|--------|-------------------------|
| `lorom` | 32K at `$8000`–`$FFFF` of banks `$00`–`$7D`, then `$FE`, `$FF` | banks `$80`–`$FF` |
| `hirom` | 64K banks from `$C0` | banks `$40`–`$7D`, and the upper halves of `$00`–`$3F` and `$80`–`$BF` |

Banks `$7E` and `$7F` are work RAM; other mappings and extension chips are not supported.

Each piece is disassembled as an image of its own, at the address of its first byte. Tracing runs across all of them: a `jsl` or `jml` into another bank, a long pointer of a `--table`, or a jump within a mirror bank continues in the piece the mapping places there, with the register widths of the caller. An instruction is decoded at the address it is reached by, so `jmp $9000` in code running in bank `$80` goes to `$80:9000`. Labels and warnings use the address of the piece; `--symbols`, `--data`, `--entry` and `--table` take any address the mapping places in the ROM, a mirror bank such as `$80` included. A name for an address outside the ROM is not needed for any line and is dropped.

With `--source`, `-o` names a directory, created if missing, that receives one file per piece, `bank_00.s`, `bank_01.s` and so on, named after the bank of the piece. A directory that already holds a `bank_*.s` this ROM has no piece for is refused, so the banks of another ROM are never assembled along with these. Each file assembles back to its piece on its own; in order the pieces are the ROM without its header. Operands into other pieces keep their numeric address, so the files do not depend on each other. Without `--source` the listing runs through all pieces.

```sh
mos65xx-disasm --map auto --auto --source -o game game.smc
for f in game/bank_*.s; do mos65xx-asm -c 65816 "$f" -o "${f%.s}.bin"; done
cat game/bank_*.bin > again.sfc   # the ROM without its copier header
```

### NES ROMs

`--map nes` reads an iNES or NES 2.0 file (`--map auto` does too, by its signature) and disassembles its PRG at the 6502 level; `-c 6502x` adds the undocumented opcodes some games use. The CHR is graphics and is not read. A trainer is skipped. stderr names the mapper and the PRG size. Old dumps often carry a dumper's signature in bytes 7 to 15 of the header; then only byte 6 gives the mapper, as the NES 2.0 specification says, and stderr says so. A header is taken for NES 2.0 only where the sizes it gives fit the file, and not where the file is exactly what the iNES sizes say and not what the NES 2.0 sizes say. The PRG is cut into the banks the mapper switches:

| Mappers | Boards | Banks |
|---------|--------|-------|
| 0, 3, 87, 185 | NROM, CNROM and others that switch only CHR | 8K, 16K or 32K that never move; 16K is mirrored at `$8000` and `$C000` |
| 1, 2, 71, 94 | MMC1, UxROM | 16K switched in at `$8000`, the last fixed at `$C000` (MMC1 in the mode it powers up in) |
| 1 beyond 256K | MMC1 SUROM, SXROM | two halves of 256K, each with 16K switched in at `$8000` and its last fixed at `$C000`; bit 4 of the first CHR bank register picks the half |
| 4, 118, 119 | MMC3 | 8K switched in at `$8000` or `$A000`, the last two fixed at `$C000` and `$E000` (PRG mode 0) |
| 7, 11, 34, 66, 79 | AxROM, Color Dreams, BNROM, GxROM, NINA | 32K switched in at `$8000`, none fixed |

Other mappers are refused. A PRG of 32K at most switches nothing on the boards with 16K or 32K banks and is read as if it did not switch; MMC3 switches 8K banks within it all the same. An MMC3 bank goes to `$A000` where more of its `jsr` and `jmp` operands point there than to `$8000`–`$9FFF`.

The 6502 has no bank byte, so the disassembler lends one: the bank byte of an address is the index of the bank in the PRG. The second bank of a UxROM is `$018000`–`$01BFFF`, its fixed one, the last of eight, starts at `$07C000`. `--entry`, `--table`, `--data`, `--symbols`, the listing and the warnings use these addresses. An address without a bank byte is one of the first bank, or of a fixed bank if the first does not cover it (with several, the first; with a bank byte, the first from that bank on, so on SUROM the one of its half), so `--entry '$c123'` reaches the fixed bank of a UxROM, with no switched bank known there; `--entry '$01c123'` runs the same code with the second bank switched in. A bank byte past the last bank is refused. Each bank's source is disassembled at its CPU address (`.org $8000`), so it assembles back to its bank with `mos65xx-asm` at the 6502 level; `bank_00.s`, `bank_01.s` and so on are, in order, the PRG.

Tracing starts at the vectors of each bank that covers `$FFFA`: the fixed bank, or every bank of a board without one. A jump, call, branch or table pointer reaches its own bank and the fixed ones. Tracing follows the writes that switch banks, as far as it can tell the bank number:

- A path knows the constants it loads into A, X and Y (`lda #`, `tax`, `inx`, `lsr a`, `and #` and the like), the bits of A that `and`, `ora`, `eor` and shifts leave known, the last value it stored to RAM (`$0000`–`$07FF`) for a load from there, and the last byte it pushed for the next pull, up to the next conditional branch, on both of its ways, since it may close a loop whose later rounds hold other values. An instruction that changes a register some other way (`adc`, a load from elsewhere) forgets that register; one not known to keep them forgets all.
- A store of a known bank number to a bank register switches the path to that bank: code in the fixed bank goes on there, and its jumps and calls into the switched window reach that bank. After an unknown number, paths into the switched window end. A store through an unknown index counts for each address it may reach: where all those that reach a bank register agree, the bank is known; otherwise it is not. On a board without a fixed bank the path keeps its bank, since such code has to sit where each bank has the same.
- MMC1 takes its five serial writes along the path, each bit on its own; a branch in the middle of them makes the bank unknown. With two halves, the half comes from bit 4 of the first CHR bank register, or else from the bank the code runs in, and a write that picks the half switches as well; code in a fixed bank goes on in the fixed bank of the new half. MMC3 takes registers 6 and 7 after their selection; a path knows the bank of each of its two switched windows, and jumps into either reach that bank. A jump into a window whose bank is unknown ends, unless it comes from code running in that window. A selection with bit 6 set (PRG mode 1) is not followed: the register counts as unknown.
- A call goes on in the bank its routine switches to, if its first instructions tell that: up to `rts`, along both ways of each branch, at most 256 instructions in all. A way that calls or stops is left out, and so is one that switches to an unknown bank, which is taken for one that restores the bank it was called in. Where the rest agree, the path goes on in their bank; where they do not, or none is left, the bank is unknown. Where no way returns, the path keeps its bank, though on MMC3 it forgets the banks of both windows.

The path that reaches an instruction first decides its bank: a routine in the fixed bank, called from several banks, is traced once, in the bank of its first caller. Code in a fixed bank reached from an `--entry` runs on in the bank of that entry. A bank that is only switched to with a number from memory other than a constant stored on the same path stays data unless an `--entry` with its bank byte or a table in it leads into it. So a board without switching typically comes out with about a quarter of its PRG as code, and the others with a few percent, more where they switch with constants.

```sh
mos65xx-disasm --map auto --auto --source -o game game.nes
for f in game/bank_*.s; do mos65xx-asm "$f" -o "${f%.s}.bin"; done
cat game/bank_*.bin > prg.bin     # the PRG of game.nes
```

### Bytes printed as data

A line is printed as `.byte` whenever its instruction form would not assemble back to the same bytes:

- the bytes are marked with `--data`, or in tracing mode no path reaches them;
- the opcode is not defined at the CPU level, or the image ends in the middle of the instruction;
- the opcode is a second encoding of an instruction that has a preferred one (`$EB` is `sbc #` like `$E9`; `jam` has twelve opcodes).

An operand whose value alone would make the assembler pick another size carries the prefix that keeps its own: `lda a:$0012` for an absolute address below `$100`, `lda f:$001234` for a long address the assembler would shorten.

### Symbol File Format

One entry per line, either `address name` or `name = address`. Addresses accept `$hex`, `0xhex`, `%binary` or decimal, up to `$FFFF`, or up to `$FFFFFF` on the 65C816. Blank lines and lines starting with `#` or `;` are ignored. A symbol file holds at most 16 MiB; `-` reads it from stdin, if the image comes from a file.

```
$1000 main
0x2000 table
1024 start
```

A name has to be a symbol name the assembler accepts (so neither `a` nor `equ`) of at most 128 characters, no two addresses can share a name, and at most 65,536 addresses can have one, across all banks of a ROM; the file is rejected otherwise, with the line at fault. Naming an address twice is allowed, and the last name wins.

A name is used for the line at its address and for the relative branches to it (`Bxx`, `BRA`, `BBRn`, `BBSn`, and `BRL` and `PER` on the 65C816). The operands of `jmp`, `jsr` and data instructions keep their numeric address. A name that falls on no line, because its address lies outside the image or inside an instruction, is listed at the top as `name = $address`; in `--source` mode that line is the equate that lets references to it assemble. A generated label never takes a name that is given.

`mos65xx-asm --sym` writes this format: one `name = $address` line per symbol whose value is an address of the CPU level the source ends at. Equates with other values, local labels and names longer than 128 characters are written as comments, and after 65,536 lines the rest are counted in a closing comment, so the file can be passed to `--symbols` as it is. The symbol table is written before the image: a run that cannot write the table does not touch the image.

## Library Usage

```rust
use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;
use mos65xx_disasm::disassembler::Disassembler;

let mut asm = Assembler::new(Cpu::M65C02, 0xC000);
asm.assemble("main.s", "    lda #1\n    sta $0200\n").unwrap();
let image = generate_binary(&asm.result.runs).unwrap();

let dis = Disassembler::new(image, 0xC000, Cpu::M65C02).unwrap();
print!("{}", dis.source());
```

`mos65xx-core` owns the CPU levels, the opcode tables and the line tokenizer. `mos65xx-asm` owns the preprocessor, the expression evaluator, the encoder and the output writers. `mos65xx-disasm` owns the decoder and the listing and source generator.

`Assembler::file_access` switches `.include` and `.incbin` off, for assembling a source that must not reach the file system. `Disassembler::new` and `Disassembler::add_label` reject an image or a name that could not be assembled again, so `Disassembler::source` keeps its round-trip promise for every value it can be called on.

## Tests

```sh
cargo test
```

- Unit tests in every crate.
- Opcode listings for six CPU variants in `crates/mos65xx-asm/tests/goldens/`: each `.s` must assemble to its `.ref`. Five of them come from another project and have their own license; see the `README.md` in that directory.
- `crates/mos65xx-asm/tests/includes.rs`: `.include` and `.incbin` against real files.
- `crates/mos65xx-disasm/tests/roundtrip.rs`: every opcode at every CPU level with operands on the boundaries of the assembler's mode selection, on the 65C816 in three banks and with every combination of register widths, pseudo-random images, and images with given names must survive disassembly and reassembly unchanged, at the same address.
- `crates/mos65xx-cli/tests/cli.rs`: both binaries as processes, with files, pipes and exit codes.

### Fuzzing

Four [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets live in `fuzz/` and need a nightly toolchain:

```sh
cargo +nightly fuzz run assembler_pipeline   # arbitrary source text, file access off
cargo +nightly fuzz run disassemble          # arbitrary images: the lines cover the image
cargo +nightly fuzz run nes                  # arbitrary iNES files: the lines cover the PRG
cargo +nightly fuzz run roundtrip            # disassemble with given names, reassemble, compare
```

The fuzzer's default input size is a few kilobytes. Limits that only a larger source can reach, such as nesting depth, are covered by unit tests instead.

## License

MIT, see `LICENSE`. The opcode listings under `crates/mos65xx-asm/tests/goldens/`, except the one for the 65C816, are third-party files under the zlib license; the notice is in that directory.
