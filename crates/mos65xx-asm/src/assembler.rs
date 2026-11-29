//! Two-pass assembler over the preprocessed statement list.
//!
//! Pass 1 walks the statements once, settling label addresses and planning
//! every instruction (mode + canonical opcode via [`crate::encoder`]). A
//! reference to a label defined further down is planned in its absolute
//! form, so the layout never depends on a value that is not known yet.
//! Pass 2 evaluates every operand against the final symbol table,
//! validates it against the planned mode and emits the bytes.
//!
//! `.setcpu` changes the target level from that line on; `.org` repositions
//! the location counter. Data statements advance the location counter
//! without emitting an instruction: data directives and `.ds` by their
//! computed length, `.incbin` by file size (read in pass 1, since the
//! length is layout).
//!
//! Data layout rules: an expression item emits exactly `size` bytes
//! little-endian; a string item emits its bytes as written, independent of
//! `size`.
//!
//! The location counter may not pass `$10000`, and a program may not emit
//! more bytes than the address space holds. Both are checked statement by
//! statement, which also bounds the memory a hostile source can claim.
//! Writing to an address twice is an error, reported at the statement that
//! writes it the second time.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use mos65xx_core::cpu::Cpu;
use mos65xx_core::errors::Diagnostic;

use crate::directives::{
    DataItem, MAX_ERRORS, PROGRAM_TOO_LARGE, Stmt, StmtKind, TOO_MANY_ERRORS, preprocess,
};
use crate::encoder::{Plan, SymResolver, encode_instruction, plan_instruction};
use crate::expr::{Lookup, eval_expr};

/// Returned by [`Assembler::assemble`] when the source has errors; the
/// reasons are in [`Assembler::diags`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssemblyFailed;

impl std::fmt::Display for AssemblyFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("assembly failed")
    }
}

impl std::error::Error for AssemblyFailed {}

/// Size of the 65xx address space; also the upper bound of the location
/// counter (one past the last address).
const ADDRESS_SPACE: i64 = crate::directives::ADDRESS_SPACE as i64;

/// One emitted span of consecutive bytes at `pc`; never empty.
#[derive(Debug, Clone)]
pub struct Run {
    pub pc: u32,
    pub bytes: Vec<u8>,
}

/// The result of one `assemble()` call.
#[derive(Debug, Default, Clone)]
pub struct Assembled {
    /// Emitted byte spans in source order; the output writers sort by `pc`.
    pub runs: Vec<Run>,
    /// Labels plus equates. A local label `@name` is entered together
    /// with the label it belongs to, as `scope@name`.
    pub symbols: HashMap<String, i64>,
    /// Location counter after the last statement.
    pub final_pc: u32,
    /// Number of encoded instructions (data not counted).
    pub instruction_count: usize,
    /// Total bytes emitted, data included.
    pub byte_count: usize,
}

/// A two-pass assembler for the 65xx family.
#[derive(Debug, Clone)]
pub struct Assembler {
    /// Target CPU level; `.setcpu` overrides it from that line on.
    pub cpu: Cpu,
    /// Initial location counter (`.org` overrides it).
    pub origin: u32,
    /// Search paths for `.include`.
    pub include_paths: Vec<PathBuf>,
    /// Directory resolved against for `.incbin` (the main file's dir).
    pub source_root: Option<PathBuf>,
    /// Whether `.include` and `.incbin` may read files. Turn it off to
    /// assemble a source that must not reach the file system; both
    /// directives are then errors.
    pub file_access: bool,
    /// Diagnostics accumulated by the last `assemble()` call.
    pub diags: Vec<Diagnostic>,
    /// Result of the last `assemble()` call; empty unless it succeeded.
    pub result: Assembled,
}

/// The planned form of one statement, enough to re-walk it in pass 2.
enum Item<'a> {
    Ins(&'a Stmt, Plan),
    /// Data of this many bytes, encoded in pass 2.
    Data(&'a Stmt, usize),
    /// A reservation of this many bytes.
    Reserve(&'a Stmt, usize),
    /// An included binary, read in pass 1.
    IncBin(&'a Stmt, Vec<u8>),
    /// A `.org`, settled in pass 1; reapplied to the pass-2 pc.
    Org(u32),
}

impl Assembler {
    pub fn new(cpu: Cpu, origin: u32) -> Self {
        Self {
            cpu,
            origin,
            include_paths: Vec::new(),
            source_root: None,
            file_access: true,
            diags: Vec::new(),
            result: Assembled::default(),
        }
    }

    /// Assemble `source` (main file named `main_name`) into
    /// [`Assembler::result`]. Fails when the diagnostics contain an error;
    /// `diags` is populated either way.
    pub fn assemble(&mut self, main_name: &str, source: &str) -> Result<(), AssemblyFailed> {
        self.diags.clear();
        self.result = Assembled::default();
        let diags = &mut self.diags;

        let (stmts, equ) = preprocess(
            source,
            main_name,
            &self.include_paths,
            self.file_access,
            diags,
        )
        .map_err(|()| AssemblyFailed)?;

        // Equates are defined at parse time; labels settle in pass 1.
        let mut symbols: HashMap<String, i64> = equ;
        let mut items: Vec<Item<'_>> = Vec::with_capacity(stmts.len());
        let mut pc = i64::from(self.origin);
        let mut emitted = 0i64;
        let mut cpu = self.cpu;
        let mut errors = 0usize;

        // ---- Pass 1: layout ------------------------------------------
        for s in &stmts {
            let mut fail = |message: String| {
                diags.push(s.error(message));
                errors += 1;
            };
            // Each arm yields the number of bytes the statement emits.
            let len: i64 = match &s.kind {
                StmtKind::Label(name) => {
                    if symbols.insert(name.clone(), pc).is_some() {
                        fail(format!("symbol `{name}` is already defined"));
                    }
                    0
                }
                StmtKind::SetCpu(name) => {
                    match Cpu::parse(name) {
                        Some(c) => cpu = c,
                        None => fail(format!("unknown CPU `{name}`")),
                    }
                    0
                }
                StmtKind::Org(text) => {
                    match eval_at(text, pc, &symbols) {
                        // `$10000`, one past the last address, is where the
                        // counter stands after a byte at `$FFFF`.
                        Ok(v) if (0..=ADDRESS_SPACE).contains(&v) => {
                            pc = v;
                            items.push(Item::Org(v as u32));
                        }
                        Ok(v) => fail(format!(".org out of range: {v}")),
                        Err(e) => fail(format!(".org: {e}")),
                    }
                    0
                }
                StmtKind::Ins { mnemonic, operands } => {
                    let res = SymResolver::new(&symbols, true, pc as u32);
                    match plan_instruction(cpu, mnemonic, operands, &res) {
                        Ok(plan) => {
                            items.push(Item::Ins(s, plan));
                            i64::from(plan.len)
                        }
                        Err(e) => {
                            fail(e);
                            0
                        }
                    }
                }
                StmtKind::Data { size, items: its } => {
                    let len = data_len(*size, its);
                    items.push(Item::Data(s, len as usize));
                    len
                }
                // The size is layout: it must be settled now.
                StmtKind::Reserve { count, .. } => match eval_at(count, pc, &symbols) {
                    Ok(n) if (0..=ADDRESS_SPACE).contains(&n) => {
                        items.push(Item::Reserve(s, n as usize));
                        n
                    }
                    Ok(n) => {
                        fail(format!(".ds count out of range: {n}"));
                        0
                    }
                    Err(e) => {
                        fail(format!(".ds count: {e}"));
                        0
                    }
                },
                StmtKind::IncBin(path) => {
                    let p = resolve_bin_path(path, &self.source_root);
                    match read_bounded(&p, self.file_access) {
                        Ok(bytes) => {
                            let n = bytes.len() as i64;
                            items.push(Item::IncBin(s, bytes));
                            n
                        }
                        Err(e) => {
                            fail(format!(".incbin `{}`: {e}", p.display()));
                            0
                        }
                    }
                }
            };
            pc += len;
            emitted += len;
            if pc > ADDRESS_SPACE {
                fail("location counter passes $FFFF".to_string());
                return Err(AssemblyFailed);
            }
            if emitted > ADDRESS_SPACE {
                fail(PROGRAM_TOO_LARGE.to_string());
                return Err(AssemblyFailed);
            }
            if errors >= MAX_ERRORS {
                diags.push(Diagnostic::error(TOO_MANY_ERRORS, &s.file, s.line));
                return Err(AssemblyFailed);
            }
        }
        if errors > 0 {
            return Err(AssemblyFailed);
        }
        let final_pc = pc as u32;

        // ---- Pass 2: encode ------------------------------------------
        let mut runs: Vec<Run> = Vec::new();
        let mut written = vec![false; ADDRESS_SPACE as usize];
        let mut pc = self.origin;
        let mut instruction_count = 0usize;
        let mut errors = 0usize;

        for item in &items {
            // The length comes from pass 1, so that the statements after a
            // failed one keep their addresses and their own diagnostics.
            let (s, len, bytes) = match item {
                Item::Org(v) => {
                    pc = *v;
                    continue;
                }
                Item::Ins(s, plan) => {
                    let StmtKind::Ins { mnemonic, operands } = &s.kind else {
                        unreachable!("Item::Ins without an instruction")
                    };
                    instruction_count += 1;
                    let res = SymResolver::new(&symbols, false, pc);
                    let bytes = encode_instruction(mnemonic, plan, operands, pc, &res);
                    (*s, usize::from(plan.len), bytes)
                }
                Item::Data(s, len) => (*s, *len, encode_data(s, &symbols, pc)),
                Item::Reserve(s, len) => (*s, *len, encode_fill(s, *len, &symbols, pc)),
                Item::IncBin(s, bytes) => (*s, bytes.len(), Ok(bytes.clone())),
            };
            let start = pc as usize;
            pc += len as u32;
            let result =
                bytes.and_then(
                    |bytes| match written[start..start + len].iter().position(|w| *w) {
                        Some(at) => Err(format!(
                            "address ${:04X} is written a second time",
                            start + at
                        )),
                        None => Ok(bytes),
                    },
                );
            match result {
                Ok(bytes) => {
                    debug_assert_eq!(bytes.len(), len);
                    written[start..start + len].fill(true);
                    if !bytes.is_empty() {
                        runs.push(Run {
                            pc: start as u32,
                            bytes,
                        });
                    }
                }
                Err(e) => {
                    diags.push(s.error(e));
                    errors += 1;
                    if errors >= MAX_ERRORS {
                        diags.push(Diagnostic::error(TOO_MANY_ERRORS, &s.file, s.line));
                        break;
                    }
                }
            }
        }
        if errors > 0 {
            return Err(AssemblyFailed);
        }

        self.result = Assembled {
            byte_count: runs.iter().map(|r| r.bytes.len()).sum(),
            runs,
            symbols,
            final_pc,
            instruction_count,
        };
        Ok(())
    }
}

/// Evaluate `text` with `pc` as `*` and `symbols` as the name table.
fn eval_at(text: &str, pc: i64, symbols: &HashMap<String, i64>) -> Result<i64, String> {
    eval_expr(text, Some(pc as u64), &|name| match symbols.get(name) {
        Some(v) => Lookup::Num(*v),
        None => Lookup::Undefined,
    })
    .map_err(|e| format!("bad expression `{text}`: {e}"))
}

/// Byte length of a data statement: expression items take `size` bytes,
/// string items their own length.
fn data_len(size: u8, items: &[DataItem]) -> i64 {
    items
        .iter()
        .map(|i| match i {
            DataItem::Expr(_) => i64::from(size),
            DataItem::Str(s) => s.len() as i64,
        })
        .sum()
}

fn resolve_bin_path(path: &str, source_root: &Option<PathBuf>) -> PathBuf {
    let p = Path::new(path);
    match source_root {
        Some(root) if p.is_relative() && root.join(p).is_file() => root.join(p),
        _ => p.to_path_buf(),
    }
}

/// Read a file that has to fit the address space, without ever holding
/// more than that in memory. Only a regular file qualifies: a pipe or a
/// device could block or never end.
fn read_bounded(path: &Path, file_access: bool) -> Result<Vec<u8>, String> {
    if !file_access {
        return Err("file access is disabled".to_string());
    }
    if !path.is_file() {
        return Err("not a readable regular file".to_string());
    }
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(ADDRESS_SPACE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as i64 > ADDRESS_SPACE {
        return Err("larger than the 64K address space".to_string());
    }
    Ok(bytes)
}

/// Evaluate a data value that has to fit `size` bytes unsigned.
fn eval_sized(
    text: &str,
    size: u8,
    symbols: &HashMap<String, i64>,
    pc: u32,
) -> Result<i64, String> {
    let v = eval_at(text, i64::from(pc), symbols)?;
    if (0..1i64 << (size * 8)).contains(&v) {
        Ok(v)
    } else {
        Err(format!("value out of range for {size} byte(s): {v}"))
    }
}

/// Encode one data statement.
fn encode_data(s: &Stmt, symbols: &HashMap<String, i64>, pc: u32) -> Result<Vec<u8>, String> {
    let StmtKind::Data { size, items } = &s.kind else {
        unreachable!("Item::Data without a data statement")
    };
    let mut out = Vec::with_capacity(data_len(*size, items) as usize);
    for item in items {
        match item {
            DataItem::Str(text) => out.extend_from_slice(text.as_bytes()),
            DataItem::Expr(text) => {
                let v = eval_sized(text, *size, symbols, pc)?;
                out.extend_from_slice(&v.to_le_bytes()[..usize::from(*size)]);
            }
        }
    }
    Ok(out)
}

/// Encode one `.ds` reservation of `count` bytes.
fn encode_fill(
    s: &Stmt,
    count: usize,
    symbols: &HashMap<String, i64>,
    pc: u32,
) -> Result<Vec<u8>, String> {
    let StmtKind::Reserve { fill, .. } = &s.kind else {
        unreachable!("Item::Reserve without a reservation")
    };
    let byte = match fill {
        Some(text) => eval_sized(text, 1, symbols, pc)? as u8,
        None => 0,
    };
    Ok(vec![byte; count])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assemble(cpu: Cpu, src: &str) -> (Assembler, Assembled) {
        let mut a = Assembler::new(cpu, 0);
        a.assemble("test.s", src)
            .unwrap_or_else(|_| panic!("assembly failed: {:#?}", a.diags));
        let r = a.result.clone();
        (a, r)
    }

    fn image(r: &Assembled) -> Vec<u8> {
        r.runs
            .iter()
            .flat_map(|run| run.bytes.iter())
            .copied()
            .collect()
    }

    #[test]
    fn simple_layout() {
        let (_, r) = assemble(Cpu::M6502, "start:\n    lda #$12\n    bne start\n");
        assert_eq!(r.symbols["start"], 0);
        assert_eq!(r.final_pc, 4);
        assert_eq!(r.instruction_count, 2);
        // lda #$12 (2) + bne start (offset 0-4 = 0xFC)
        assert_eq!(image(&r), vec![0xA9, 0x12, 0xD0, 0xFC]);
    }

    /// The error messages of a source that must not assemble.
    fn errors_of(src: &str) -> Vec<String> {
        let mut a = Assembler::new(Cpu::M6502, 0);
        a.assemble("test.s", src).unwrap_err();
        assert!(a.result.runs.is_empty());
        let messages: Vec<String> = a.diags.iter().map(|d| d.message.clone()).collect();
        assert!(!messages.is_empty(), "failure without a diagnostic");
        messages
    }

    #[test]
    fn forward_references_take_the_absolute_form() {
        // Data after code, the usual layout: `msg` is not known in pass 1.
        let (_, r) = assemble(
            Cpu::M6502,
            ".org $1000\n    lda msg,x\n    jmp done\ndone:\n    rts\nmsg: .byte \"hi\"\n",
        );
        assert_eq!(r.symbols["msg"], 0x1007);
        assert_eq!(
            image(&r),
            vec![0xBD, 0x07, 0x10, 0x4C, 0x06, 0x10, 0x60, 0x68, 0x69]
        );
        // A forward reference into the zero page is absolute as well...
        let (_, r) = assemble(Cpu::M6502, "    lda L\nL: .byte $00\n");
        assert_eq!(image(&r), vec![0xAD, 0x03, 0x00, 0x00]);
        // ...while a backward one gets the short form.
        let (_, r) = assemble(Cpu::M6502, "L: .byte $00\n    lda L\n");
        assert_eq!(image(&r), vec![0x00, 0xA5, 0x00]);
    }

    #[test]
    fn byte_operators_and_local_labels() {
        let src = "\
        .org $c000
first:  ldx #3
@loop:  dex
        bne @loop
        lda #<table
        ldy #>table
        jmp @done
@done:  rts
second: ldx #3
@loop:  dex
        bne @loop
        beq first@loop
table:  .byte <second@loop, >second@loop, <table, >*
        .word second@loop
";
        let (_, r) = assemble(Cpu::M6502, src);
        assert_eq!(
            image(&r),
            [
                0xA2, 0x03, 0xCA, 0xD0, 0xFD, 0xA9, 0x14, 0xA0, 0xC0, 0x4C, 0x0C, 0xC0, 0x60, 0xA2,
                0x03, 0xCA, 0xD0, 0xFD, 0xF0, 0xEE, 0x0F, 0xC0, 0x14, 0xC0, 0x0F, 0xC0,
            ]
        );
        assert_eq!(r.symbols["first@loop"], 0xC002);
        assert_eq!(r.symbols["first@done"], 0xC00C);
        assert_eq!(r.symbols["second@loop"], 0xC00F);
        assert_eq!(r.symbols.len(), 6);

        let e = errors_of("a1:\n@x: nop\n@x: nop\n");
        assert!(e[0].contains("symbol `a1@x` is already defined"), "{e:?}");
        let e = errors_of("a1:\n@x: nop\nb1:\n bne @x\n");
        assert!(e[0].contains("undefined symbol `b1@x`"), "{e:?}");
        // The high byte of a forward reference is known to fit a byte only
        // in pass 2; the immediate form takes it either way.
        assert!(errors_of("lda #later\n.org $1234\nlater:\n")[0].contains("out of range"));
    }

    #[test]
    fn duplicate_label_is_an_error() {
        let e = errors_of("again:\n    nop\nagain:\n    nop\n");
        assert!(e[0].contains("already defined"), "{e:?}");
    }

    #[test]
    fn address_space_is_bounded() {
        let e = errors_of(".org $ffff\n    nop\n    nop\n");
        assert!(e[0].contains("location counter"), "{e:?}");
        let e = errors_of(".org $10001\n");
        assert!(e[0].contains("out of range"), "{e:?}");
        // One past the last address is where the counter may stand...
        let (_, r) = assemble(Cpu::M6502, ".org $ffff\n    nop\n.org *\nend:\n");
        assert_eq!(r.symbols["end"], 0x10000);
        // ...but nothing can be put there.
        let e = errors_of(".org $10000\n    nop\n");
        assert!(e[0].contains("location counter"), "{e:?}");
        // The last address is usable.
        let (_, r) = assemble(Cpu::M6502, ".org $ffff\n    nop\n");
        assert_eq!(r.final_pc, 0x10000);
        // Rewinding does not make room for more than 64K of output.
        let e = errors_of(".rept 3\n.org 0\n.ds $8000\n.endr\n");
        assert!(e[0].contains("more than 64K"), "{e:?}");
    }

    #[test]
    fn data_errors_carry_a_diagnostic() {
        assert!(errors_of("    .byte nope\n")[0].contains("undefined symbol"));
        assert!(errors_of("    .byte 256\n")[0].contains("out of range"));
        assert!(errors_of("    .ds 2, 256\n")[0].contains("out of range"));
        assert!(errors_of("    .ds 2, nope\n")[0].contains("undefined symbol"));
        assert!(errors_of("    .ds nope\n")[0].contains("undefined symbol"));
    }

    #[test]
    fn data_widths_and_strings() {
        let (_, r) = assemble(Cpu::M6502, "    .long $FFFFFFFF\n    .word end\nend:\n");
        assert_eq!(image(&r), vec![0xFF, 0xFF, 0xFF, 0xFF, 0x06, 0x00]);
        // A string is emitted byte for byte, so the layout agrees with it.
        let (_, r) = assemble(Cpu::M6502, "    .byte \"\u{e9}\"\nafter:\n");
        assert_eq!(image(&r), vec![0xC3, 0xA9]);
        assert_eq!(r.symbols["after"], 2);
    }

    #[test]
    fn error_storms_are_cut_short() {
        let e = errors_of(".rept 100000\nagain:\n.endr\n");
        assert_eq!(e.len(), MAX_ERRORS + 1);
        assert_eq!(e[MAX_ERRORS], TOO_MANY_ERRORS);
    }

    #[test]
    fn writing_an_address_twice_is_located() {
        let mut a = Assembler::new(Cpu::M6502, 0);
        a.assemble("t.s", ".org $10\n    .byte 1,2,3\n.org $11\n    nop\n")
            .unwrap_err();
        assert_eq!(
            a.diags[0].to_string(),
            "t.s:4: error: address $0011 is written a second time"
        );
        // A reservation of nothing writes nothing.
        let (_, r) = assemble(Cpu::M6502, "    nop\n.org 0\n    .ds 0\n");
        assert_eq!(r.runs.len(), 1);
    }

    #[test]
    fn pass_two_reports_every_error() {
        let e = errors_of("    lda nope1\n    lda #300\n    .byte 256\nl:  jmp l\n");
        assert_eq!(e.len(), 3, "{e:?}");
        assert!(e[0].contains("nope1") && e[1].contains("300") && e[2].contains("256"));
    }

    #[test]
    fn file_access_can_be_switched_off() {
        let mut a = Assembler::new(Cpu::M6502, 0);
        a.file_access = false;
        for src in ["    .incbin \"Cargo.toml\"\n", ".include \"Cargo.toml\"\n"] {
            a.assemble("t.s", src).unwrap_err();
            assert!(a.diags[0].message.contains("file access is disabled"));
        }
        // A macro cannot smuggle the directive past the switch.
        for call in ["m .incbin", "m .include"] {
            let src = format!(".macro m d\n    d \"Cargo.toml\"\n.endmacro\n    {call}\n");
            a.assemble("t.s", &src).unwrap_err();
            assert!(
                a.diags[0].message.contains("file access is disabled"),
                "{call}: {:?}",
                a.diags
            );
        }
    }

    #[test]
    fn errors_name_the_macro_they_come_from() {
        let src = ".macro inner v\n    lda v\n.endmacro\n.macro outer\n    inner nope\n    .byte 256\n.endmacro\n    outer\n    lda nope\n";
        let e = errors_of(src);
        assert_eq!(e.len(), 3, "{e:?}");
        assert!(
            e[0].ends_with("undefined symbol `nope` (in macro `inner`)"),
            "{e:?}"
        );
        assert!(e[1].ends_with("256 (in macro `outer`)"), "{e:?}");
        assert!(e[2].ends_with("undefined symbol `nope`"), "{e:?}");
    }

    #[test]
    fn a_failed_run_leaves_no_stale_result() {
        let mut a = Assembler::new(Cpu::M6502, 0);
        a.assemble("test.s", "    nop\n").unwrap();
        a.assemble("test.s", "    lda nope\n").unwrap_err();
        assert!(a.result.runs.is_empty());
    }

    #[test]
    fn org_and_setcpu() {
        let (_, r) = assemble(
            Cpu::M6502,
            ".org $100\n    nop\n.setcpu \"65C02\"\n    bra *+3\n",
        );
        // 0x100 + nop(1) + bra(2)
        assert_eq!(r.final_pc, 0x103);
        // `bra` only exists on the C02 level: proves `.setcpu` applied
        assert_eq!(image(&r), vec![0xEA, 0x80, 0x01]);
    }

    #[test]
    fn data_and_reserve() {
        let (_, r) = assemble(
            Cpu::M6502,
            "    .byte $12, $34, \"ab\"\n    .word $5678\n    .ds 3, $AA\n",
        );
        assert_eq!(
            image(&r),
            vec![0x12, 0x34, 0x61, 0x62, 0x78, 0x56, 0xAA, 0xAA, 0xAA]
        );
        assert_eq!(r.final_pc, 9);
        assert_eq!(r.instruction_count, 0);
        assert_eq!(r.byte_count, 9);
    }

    #[test]
    fn data_out_of_range_is_an_error() {
        let mut a = Assembler::new(Cpu::M6502, 0);
        a.assemble("test.s", "    .word $12345\n").unwrap_err();
        assert!(a.diags.iter().any(|d| d.message.contains("out of range")));
    }

    #[test]
    fn error_directive_aborts() {
        let mut a = Assembler::new(Cpu::M6502, 0);
        a.assemble("test.s", "    .error \"boom\"\n    nop\n")
            .unwrap_err();
        assert!(a.diags.iter().any(|d| d.message == "boom"));
    }
}
