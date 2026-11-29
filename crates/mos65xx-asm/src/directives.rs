//! Source preprocessing: `.include` expansion, conditional assembly,
//! macros, `.rept` loops, equates, and the parsing of each surviving line
//! into a [`Stmt`].
//!
//! The walk is a single pass over the include-expanded lines:
//!
//! * `.if expr` assembles its block when `expr` is non-zero; `.ifeq`,
//!   `.ifne`, `.ifgt`, `.iflt`, `.ifge` and `.ifle` compare `expr` with
//!   zero; `.ifdef name` / `.ifndef name` test whether an equate exists.
//!   `.else` switches branch, `.endif` (or `.endc`) closes the block.
//! * `.macro name [p1, p2, ...]` / `.endmacro` define a macro; a line whose
//!   first word is the macro name invokes it, with comma-separated
//!   arguments substituted for the parameter names. Names are
//!   case-insensitive. Expansion is recursive, bounded by
//!   [`MAX_MACRO_DEPTH`] and [`MAX_EXPANDED_LINES`].
//! * `.rept N` / `.endr` repeats a block N times.
//! * `name = expr` (or `name equ expr`) defines an equate.
//!
//! Conditions, repeat counts and equates are evaluated here, before any
//! label has an address. They can therefore use numbers and earlier
//! equates, but neither labels nor the location counter `*`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use mos65xx_core::errors::Diagnostic;
use mos65xx_core::operands::{Operand, parse_operand};
use mos65xx_core::tokens::{is_ident, split_label, split_operands, strip_comment};

use crate::expr::{Lookup, eval_expr};

/// A preprocessed source line with its location.
#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    /// 1-based line number in `file`.
    pub line: usize,
    /// File the line came from (includes carry their own names).
    pub file: String,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    /// `name:` at the start of a line.
    Label(String),
    /// An instruction: lowercase mnemonic plus operands as written.
    Ins { mnemonic: String, ops: Vec<Operand> },
    /// `.org expr` (or `* = expr`).
    Org(String),
    /// `.setcpu "65C02"`.
    SetCpu(String),
    /// `.byte` / `.word` / `.long` and their aliases.
    Data { size: u8, items: Vec<DataItem> },
    /// `.ds N [, fill]` — reserve bytes.
    Reserve { count: String, fill: Option<String> },
    /// `.incbin "file"`.
    IncBin(String),
}

#[derive(Debug, Clone)]
pub enum DataItem {
    /// A numeric expression.
    Expr(String),
    /// A quoted byte string.
    Str(String),
}

/// Nesting limit for macro expansion.
pub const MAX_MACRO_DEPTH: usize = 32;
/// Nesting limit for `.include`.
pub const MAX_INCLUDE_DEPTH: usize = 16;
/// Upper bound on the lines produced by includes, macros and `.rept`
/// together, so that no source can expand without limit.
pub const MAX_EXPANDED_LINES: usize = 1_000_000;
/// Errors reported before the run gives up. A source that is wrong in a
/// loop would otherwise produce a diagnostic per expanded line.
pub const MAX_ERRORS: usize = 100;

/// Final diagnostic of a run that hit [`MAX_ERRORS`].
pub const TOO_MANY_ERRORS: &str = "too many errors, giving up";

/// One source line: where it came from and its comment-free text.
#[derive(Clone)]
struct Line {
    file: String,
    no: usize,
    text: String,
}

struct Macro {
    params: Vec<String>,
    body: Vec<String>,
}

struct Ctx {
    macros: HashMap<String, Macro>,
    equ: HashMap<String, i64>,
    diags: Vec<Diagnostic>,
    errors: usize,
    depth: usize,
    expanded: usize,
}

impl Ctx {
    fn error(&mut self, msg: impl Into<String>, at: &Line) {
        self.errors += 1;
        if self.errors <= MAX_ERRORS {
            self.diags.push(Diagnostic::error(msg, &at.file, at.no));
        }
        if self.errors == MAX_ERRORS {
            self.diags
                .push(Diagnostic::error(TOO_MANY_ERRORS, &at.file, at.no));
        }
    }

    /// Whether the error limit is reached and processing should stop.
    fn gave_up(&self) -> bool {
        self.errors >= MAX_ERRORS
    }

    /// Evaluate against the equate table only; there is no location
    /// counter at this stage.
    fn eval(&mut self, text: &str, at: &Line) -> Option<i64> {
        let value = eval_expr(text, None, &|name| match self.equ.get(name) {
            Some(v) => Lookup::Num(*v),
            None => Lookup::Undefined,
        });
        match value {
            Ok(v) => Some(v),
            Err(e) => {
                self.error(format!("bad expression `{text}`: {e}"), at);
                None
            }
        }
    }

    /// Charge `lines` against the expansion budget; `false` (with a
    /// diagnostic) when it is exhausted.
    fn spend(&mut self, lines: usize, at: &Line) -> bool {
        self.expanded = self.expanded.saturating_add(lines);
        if self.expanded > MAX_EXPANDED_LINES {
            self.error(format!("expansion exceeds {MAX_EXPANDED_LINES} lines"), at);
            return false;
        }
        true
    }
}

/// Preprocess `source` (main file `main_name`) into statements.
///
/// Returns the statement list and the equate table, which the assembler
/// copies into its symbol table before pass 1. Diagnostics are appended to
/// `diags`; any error fails the call.
pub(crate) fn preprocess(
    source: &str,
    main_name: &str,
    include_paths: &[PathBuf],
    diags: &mut Vec<Diagnostic>,
) -> Result<(Vec<Stmt>, HashMap<String, i64>), ()> {
    let mut ctx = Ctx {
        macros: HashMap::new(),
        equ: HashMap::new(),
        diags: Vec::new(),
        errors: 0,
        depth: 0,
        expanded: 0,
    };

    let mut lines = Vec::new();
    let mut stmts = Vec::new();
    if push_lines(source, main_name, include_paths, 0, &mut ctx, &mut lines).is_ok() {
        process_block(&lines, &mut ctx, &mut stmts);
    }
    diags.append(&mut ctx.diags);
    if ctx.errors > 0 {
        return Err(());
    }
    Ok((stmts, ctx.equ))
}

/// Append the lines of `source` to `out`, expanding `.include` recursively.
fn push_lines(
    source: &str,
    file: &str,
    include_paths: &[PathBuf],
    depth: usize,
    ctx: &mut Ctx,
    out: &mut Vec<Line>,
) -> Result<(), ()> {
    let dir = Path::new(file)
        .parent()
        .filter(|p| !p.as_os_str().is_empty());
    for (idx, raw) in source.lines().enumerate() {
        let text = strip_comment(raw).trim();
        if text.is_empty() {
            continue;
        }
        let line = Line {
            file: file.to_string(),
            no: idx + 1,
            text: text.to_string(),
        };
        if directive(text) != ".include" {
            if !ctx.spend(1, &line) {
                return Err(());
            }
            out.push(line);
            continue;
        }
        if depth == MAX_INCLUDE_DEPTH {
            ctx.error(
                format!(".include nested deeper than {MAX_INCLUDE_DEPTH} levels"),
                &line,
            );
            return Err(());
        }
        let name = strip_quotes(rest_after_word(text));
        let Some(path) = resolve_include_path(name, dir, include_paths) else {
            ctx.error(format!("include file not found: `{name}`"), &line);
            return Err(());
        };
        let content = std::fs::read_to_string(&path).map_err(|e| {
            ctx.error(
                format!("cannot read include `{}`: {e}", path.display()),
                &line,
            );
        })?;
        push_lines(
            &content,
            &path.to_string_lossy(),
            include_paths,
            depth + 1,
            ctx,
            out,
        )?;
    }
    Ok(())
}

/// Resolve an include path: relative to the including file, then as
/// given, then against each `-I` directory.
fn resolve_include_path(
    name: &str,
    from_dir: Option<&Path>,
    include_paths: &[PathBuf],
) -> Option<PathBuf> {
    from_dir
        .map(|d| d.join(name))
        .into_iter()
        .chain(std::iter::once(PathBuf::from(name)))
        .chain(include_paths.iter().map(|p| p.join(name)))
        .find(|candidate| candidate.is_file())
}

pub fn strip_quotes(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

fn first_word(s: &str) -> &str {
    s.split_whitespace().next().unwrap_or("")
}

/// The first word of a line, lowercased: the directive it carries, if any.
fn directive(text: &str) -> String {
    first_word(text).to_ascii_lowercase()
}

/// The text after the first word of a line.
fn rest_after_word(text: &str) -> &str {
    text[first_word(text).len()..].trim()
}

fn opens_conditional(word: &str) -> bool {
    word.starts_with(".if")
}

fn closes_conditional(word: &str) -> bool {
    word == ".endif" || word == ".endc"
}

/// Index of the line that closes the block whose body starts at `start`,
/// skipping nested blocks of the same kind.
fn find_end(lines: &[Line], start: usize, open: &str, close: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, line) in lines.iter().enumerate().skip(start) {
        let word = directive(&line.text);
        if word == close {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        } else if word == open {
            depth += 1;
        }
    }
    None
}

/// Process a sequence of lines in which every block is complete.
fn process_block(lines: &[Line], ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    let mut i = 0;
    while i < lines.len() && !ctx.gave_up() {
        let line = &lines[i];
        let word = directive(&line.text);
        i = match word.as_str() {
            w if opens_conditional(w) => handle_if(lines, i, ctx, stmts),
            ".macro" => handle_macro_def(lines, i, ctx),
            ".rept" => handle_rept(lines, i, ctx, stmts),
            ".else" | ".endc" | ".endif" | ".endmacro" | ".endr" => {
                ctx.error(
                    format!("`{word}` without a matching opening directive"),
                    line,
                );
                i + 1
            }
            _ => {
                emit_line(line, ctx, stmts);
                i + 1
            }
        };
    }
}

/// Handle the conditional block opening at `lines[i]`; returns the index
/// of the line after it. The branch not taken is skipped unparsed.
fn handle_if(lines: &[Line], i: usize, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) -> usize {
    let line = &lines[i];
    let taken = eval_condition(line, ctx);

    let mut depth = 0usize;
    let mut else_at = None;
    let mut end_at = None;
    for (j, l) in lines.iter().enumerate().skip(i + 1) {
        let word = directive(&l.text);
        if closes_conditional(&word) {
            if depth == 0 {
                end_at = Some(j);
                break;
            }
            depth -= 1;
        } else if opens_conditional(&word) {
            depth += 1;
        } else if word == ".else" && depth == 0 && else_at.is_none() {
            else_at = Some(j);
        }
    }
    let Some(end_at) = end_at else {
        ctx.error(
            format!("`{}` without a matching .endif", directive(&line.text)),
            line,
        );
        return lines.len();
    };

    let (then_part, else_part) = match else_at {
        Some(e) => (&lines[i + 1..e], &lines[e + 1..end_at]),
        None => (&lines[i + 1..end_at], &lines[end_at..end_at]),
    };
    process_block(if taken { then_part } else { else_part }, ctx, stmts);
    end_at + 1
}

/// Evaluate the condition of an `.if`-family directive. A condition that
/// cannot be evaluated is reported and counts as false.
fn eval_condition(line: &Line, ctx: &mut Ctx) -> bool {
    let word = directive(&line.text);
    let arg = rest_after_word(&line.text);
    let test: fn(i64) -> bool = match word.as_str() {
        ".ifdef" | ".ifndef" => {
            if !is_ident(arg) {
                ctx.error(format!("`{word}` needs a symbol name"), line);
                return false;
            }
            return ctx.equ.contains_key(arg) == (word == ".ifdef");
        }
        ".if" | ".ifne" => |v| v != 0,
        ".ifeq" => |v| v == 0,
        ".ifgt" => |v| v > 0,
        ".iflt" => |v| v < 0,
        ".ifge" => |v| v >= 0,
        ".ifle" => |v| v <= 0,
        _ => {
            ctx.error(format!("unknown directive `{word}`"), line);
            return false;
        }
    };
    ctx.eval(arg, line).is_some_and(test)
}

/// `.macro name [p, ...]` ... `.endmacro`: register the macro. Returns the
/// index of the line after the definition.
fn handle_macro_def(lines: &[Line], i: usize, ctx: &mut Ctx) -> usize {
    let line = &lines[i];
    let Some(body_end) = find_end(lines, i + 1, ".macro", ".endmacro") else {
        ctx.error(".macro without a matching .endmacro", line);
        return lines.len();
    };
    // The name ends at the first blank or comma; the rest is parameters.
    let decl = rest_after_word(&line.text);
    let (name, params) = decl
        .split_once(|c: char| c == ',' || c.is_whitespace())
        .unwrap_or((decl, ""));
    let name = name.to_ascii_lowercase();
    let params: Vec<String> = params
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if !is_ident(&name) || !params.iter().all(|p| is_ident(p)) {
        ctx.error(".macro needs a name and identifier parameters", line);
        return body_end + 1;
    }
    let body = lines[i + 1..body_end]
        .iter()
        .map(|l| l.text.clone())
        .collect();
    if ctx
        .macros
        .insert(name.clone(), Macro { params, body })
        .is_some()
    {
        ctx.error(format!("macro `{name}` is already defined"), line);
    }
    body_end + 1
}

/// `.rept N` ... `.endr`: process the body N times. Returns the index of
/// the line after the block.
fn handle_rept(lines: &[Line], i: usize, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) -> usize {
    let line = &lines[i];
    let Some(body_end) = find_end(lines, i + 1, ".rept", ".endr") else {
        ctx.error(".rept without a matching .endr", line);
        return lines.len();
    };
    let body = &lines[i + 1..body_end];
    match ctx.eval(rest_after_word(&line.text), line) {
        Some(count @ 0..=1_000_000) => {
            let count = count as usize;
            if ctx.spend(body.len().saturating_mul(count), line) {
                for _ in 0..count {
                    if ctx.gave_up() {
                        break;
                    }
                    process_block(body, ctx, stmts);
                }
            }
        }
        Some(count) => ctx.error(format!(".rept count out of range: {count}"), line),
        None => {}
    }
    body_end + 1
}

/// Emit the statements of one ordinary line: an optional label, then a
/// directive, a macro call or an instruction.
fn emit_line(line: &Line, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    let (label, rest) = split_label(&line.text);
    if let Some(name) = label {
        push_stmt(stmts, line, StmtKind::Label(name.to_string()));
    }
    if rest.is_empty() {
        return;
    }
    let text = rest;
    let word = first_word(text);
    let args = text[word.len()..].trim();
    let word = word.to_ascii_lowercase();

    if ctx.macros.contains_key(&word) {
        invoke_macro(&word, args, line, ctx, stmts);
        return;
    }
    if let Some((name, value)) = split_equate(text) {
        if name == "*" {
            push_stmt(stmts, line, StmtKind::Org(value.to_string()));
        } else if let Some(v) = ctx.eval(value, line)
            && ctx.equ.insert(name.to_string(), v).is_some()
        {
            ctx.error(format!("symbol `{name}` is already defined"), line);
        }
        return;
    }

    let kind = match word.as_str() {
        ".org" => StmtKind::Org(args.to_string()),
        ".setcpu" => StmtKind::SetCpu(strip_quotes(args).to_string()),
        ".byte" | ".dc.b" => data(1, args),
        ".word" | ".dw" | ".dc.w" => data(2, args),
        ".long" | ".dc.l" => data(4, args),
        ".ds" | ".block" => {
            let (count, fill) = match args.split_once(',') {
                Some((count, fill)) => (count, Some(fill.trim().to_string())),
                None => (args, None),
            };
            StmtKind::Reserve {
                count: count.trim().to_string(),
                fill,
            }
        }
        ".incbin" => StmtKind::IncBin(strip_quotes(args).to_string()),
        ".warn" => {
            let message = strip_quotes(args);
            ctx.diags
                .push(Diagnostic::warning(message, &line.file, line.no));
            return;
        }
        ".error" => {
            ctx.error(strip_quotes(args), line);
            return;
        }
        w if w.starts_with('.') => {
            ctx.error(format!("unknown directive `{w}`"), line);
            return;
        }
        _ => StmtKind::Ins {
            mnemonic: word,
            ops: split_operands(args)
                .into_iter()
                .map(parse_operand)
                .collect(),
        },
    };
    push_stmt(stmts, line, kind);
}

/// Expand one macro call and process the resulting lines, which keep the
/// location of the call.
fn invoke_macro(name: &str, args_text: &str, at: &Line, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    let m = &ctx.macros[name];
    let args = split_operands(args_text);
    if args.len() > m.params.len() {
        let message = format!(
            "macro `{name}`: {} argument(s), takes at most {}",
            args.len(),
            m.params.len()
        );
        ctx.error(message, at);
        return;
    }
    let lines: Vec<Line> = m
        .body
        .iter()
        .map(|raw| Line {
            text: substitute(raw, &m.params, &args),
            ..at.clone()
        })
        .filter(|l| !l.text.is_empty())
        .collect();
    if ctx.depth == MAX_MACRO_DEPTH {
        ctx.error(
            format!("macro `{name}`: expansion nested deeper than {MAX_MACRO_DEPTH} levels"),
            at,
        );
        return;
    }
    if !ctx.spend(lines.len(), at) {
        return;
    }
    ctx.depth += 1;
    process_block(&lines, ctx, stmts);
    ctx.depth -= 1;
}

/// Replace every whole-identifier occurrence of a parameter in `body`
/// with its argument; a parameter without an argument becomes empty.
fn substitute(body: &str, params: &[String], args: &[&str]) -> String {
    let is_ident_char = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while !rest.is_empty() {
        let word_len = rest.find(|c| !is_ident_char(c)).unwrap_or(rest.len());
        if word_len == 0 {
            // Copy the run of non-identifier text up to the next word.
            let gap = rest.find(is_ident_char).unwrap_or(rest.len());
            out.push_str(&rest[..gap]);
            rest = &rest[gap..];
            continue;
        }
        let word = &rest[..word_len];
        match params.iter().position(|p| p == word) {
            Some(idx) => out.push_str(args.get(idx).copied().unwrap_or("")),
            None => out.push_str(word),
        }
        rest = &rest[word_len..];
    }
    out.trim().to_string()
}

/// Split `name = expr` / `name equ expr` / `* = expr` into `(name, expr)`.
fn split_equate(text: &str) -> Option<(&str, &str)> {
    if let Some((lhs, rhs)) = text.split_once('=') {
        let lhs = lhs.trim();
        if lhs == "*" || is_ident(lhs) {
            return Some((lhs, rhs.trim()));
        }
    }
    let mut parts = text.splitn(3, char::is_whitespace);
    let (lhs, sep, rhs) = (parts.next()?, parts.next()?, parts.next()?);
    (is_ident(lhs) && sep.eq_ignore_ascii_case("equ")).then_some((lhs, rhs.trim()))
}

fn push_stmt(stmts: &mut Vec<Stmt>, line: &Line, kind: StmtKind) {
    stmts.push(Stmt {
        kind,
        line: line.no,
        file: line.file.clone(),
    });
}

/// Parse the items of a data directive: comma-separated expressions and
/// double-quoted strings.
fn data(size: u8, args: &str) -> StmtKind {
    let mut items = Vec::new();
    let mut start = 0;
    let mut in_string = false;
    for (i, c) in args.char_indices() {
        match c {
            '"' => in_string = !in_string,
            ',' if !in_string => {
                items.push(DataItem::from_text(&args[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(DataItem::from_text(&args[start..]));
    StmtKind::Data { size, items }
}

impl DataItem {
    fn from_text(t: &str) -> Self {
        let t = t.trim();
        match t.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
            Some(inner) => DataItem::Str(inner.to_string()),
            None => DataItem::Expr(t.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Parsed = (Vec<Stmt>, HashMap<String, i64>);

    fn run(src: &str) -> Result<Parsed, Vec<String>> {
        let mut diags = vec![];
        preprocess(src, "test.s", &[], &mut diags).map_err(|()| {
            assert!(!diags.is_empty(), "failure without a diagnostic");
            diags.into_iter().map(|d| d.message).collect()
        })
    }

    /// The mnemonics (with operand text) a source expands to.
    fn code(src: &str) -> Vec<String> {
        let (stmts, _) = run(src).unwrap_or_else(|e| panic!("{e:?}"));
        stmts
            .iter()
            .filter_map(|st| match &st.kind {
                StmtKind::Ins { mnemonic, ops } => {
                    let ops: Vec<&str> = ops.iter().map(Operand::text).collect();
                    Some(format!("{mnemonic} {}", ops.join(",")).trim().to_string())
                }
                StmtKind::Label(name) => Some(format!("{name}:")),
                _ => None,
            })
            .collect()
    }

    fn error(src: &str) -> String {
        run(src).expect_err("expected an error").remove(0)
    }

    #[test]
    fn labels_and_instructions() {
        assert_eq!(
            code("start: lda #$12\nnop\n; comment only\nloop:\n  bra loop\n"),
            ["start:", "lda $12", "nop", "loop:", "bra loop"]
        );
        assert_eq!(code("lda ($12),y\n"), ["lda ($12),y"]);
        assert_eq!(code("LDA $12,X\n"), ["lda $12,X"]);
    }

    #[test]
    fn conditionals() {
        let pick = |cond: &str| code(&format!("a = 1\nz = 0\n{cond}\nnop\n.else\nrts\n.endif\n"));
        for taken in [
            ".if a",
            ".ifne a",
            ".ifeq z",
            ".ifgt a",
            ".ifge z",
            ".ifle z",
            ".iflt 0-a",
        ] {
            assert_eq!(pick(taken), ["nop"], "{taken}");
        }
        for skipped in [
            ".if z", ".ifne z", ".ifeq a", ".ifgt z", ".iflt a", ".ifle a",
        ] {
            assert_eq!(pick(skipped), ["rts"], "{skipped}");
        }
        assert_eq!(pick(".ifdef a"), ["nop"]);
        assert_eq!(pick(".ifdef nope"), ["rts"]);
        assert_eq!(pick(".ifndef nope"), ["nop"]);
        assert_eq!(pick(".if 2 * 3 - 6"), ["rts"]);
    }

    #[test]
    fn nested_conditionals_skip_as_a_unit() {
        let src = ".if 0\n.if 1\nnop\n.else\nbrk\n.endif\n.else\nrts\n.endif\nclc\n";
        assert_eq!(code(src), ["rts", "clc"]);
        // The skipped branch is not parsed at all.
        assert_eq!(code(".if 0\n.bogus\nx = 1 +\n.endc\nnop\n"), ["nop"]);
    }

    #[test]
    fn conditional_errors() {
        assert!(error(".if 1\nnop\n").contains("without a matching .endif"));
        assert!(error(".endif\n").contains("without a matching opening"));
        assert!(error(".else\n").contains("without a matching opening"));
        assert!(error(".ifxx 1\n.endif\n").contains("unknown directive"));
        assert!(error(".if nope\n.endif\n").contains("undefined symbol"));
        assert!(error(".if *\n.endif\n").contains("location counter"));
    }

    #[test]
    fn macros() {
        // Both separators between the name and the first parameter.
        for decl in [
            ".macro store, a, b",
            ".macro store a, b",
            ".MACRO Store a,b",
        ] {
            let src = format!("{decl}\nsta a\nldx b\n.endmacro\nstore $12,$34\nSTORE 1,2\n");
            assert_eq!(
                code(&src),
                ["sta $12", "ldx $34", "sta 1", "ldx 2"],
                "{decl}"
            );
        }
        // Whole identifiers only: the `a` in `sta` and `$a0` stays.
        assert_eq!(
            code(".macro m a\nsta $a0+a\n.endmacro\nm 1\n"),
            ["sta $a0+1"]
        );
        // Bodies take labels, conditionals and nested calls.
        let src = ".macro inner v\nlda #v\n.endmacro\n.macro outer n\n.if n\ntop: inner n\n.endif\n.endmacro\nouter 5\nouter 0\n";
        assert_eq!(code(src), ["top:", "lda 5"]);
    }

    #[test]
    fn macro_errors() {
        assert!(error(".macro m\nnop\n").contains("without a matching .endmacro"));
        assert!(error(".macro\n.endmacro\n").contains("needs a name"));
        assert!(error(".macro m\n.endmacro\n.macro m\n.endmacro\n").contains("already defined"));
        assert!(error(".macro m a\n.endmacro\nm 1,2\n").contains("at most 1"));
    }

    #[test]
    fn expansion_is_bounded() {
        // Unbounded depth.
        assert!(error(".macro m\nm\n.endmacro\nm\n").contains("nested deeper"));
        // Bounded depth, unbounded breadth: 2^32 lines without the budget.
        let fan = ".macro m\nm\nm\n.endmacro\nm\n";
        assert!(error(fan).contains("nested deeper") || error(fan).contains("exceeds"));
        assert!(error(".rept 1000000\nnop\nnop\n.endr\n").contains("exceeds"));
        assert!(error(".rept 1000001\n.endr\n").contains("out of range"));
        assert!(error(".rept 1000\n.rept 1000\nnop\nnop\n.endr\n.endr\n").contains("exceeds"));
    }

    #[test]
    fn error_storms_are_cut_short() {
        let all = run(".rept 100000\n.bogus\n.endr\n").unwrap_err();
        assert_eq!(all.len(), MAX_ERRORS + 1);
        assert_eq!(all[MAX_ERRORS], TOO_MANY_ERRORS);
    }

    #[test]
    fn rept() {
        assert_eq!(code(".rept 3\nnop\n.endr\n"), ["nop", "nop", "nop"]);
        assert_eq!(
            code(".rept 2\n.rept 2\nnop\n.endr\nrts\n.endr\n"),
            ["nop", "nop", "rts", "nop", "nop", "rts"]
        );
        assert_eq!(code(".rept 0\nnop\n.endr\nrts\n"), ["rts"]);
        assert!(error(".rept 2\nnop\n").contains("without a matching .endr"));
    }

    #[test]
    fn equates() {
        let (stmts, equ) = run("x = 5\ny=x*2+1\nZ equ $10\n* = $c000\n*=$c000\n").unwrap();
        assert_eq!((equ["x"], equ["y"], equ["Z"]), (5, 11, 16));
        assert!(stmts.iter().all(|s| matches!(s.kind, StmtKind::Org(_))));
        assert_eq!(stmts.len(), 2);
        assert!(error("x = 1\nx = 2\n").contains("already defined"));
        assert!(error("x = * + 1\n").contains("location counter"));
    }

    #[test]
    fn data_items() {
        let (stmts, _) = run(".byte 1, \"a,b\", 2\n.dc.w $1234\n.ds 4, $ff\n").unwrap();
        let StmtKind::Data { size: 1, items } = &stmts[0].kind else {
            panic!("expected byte data")
        };
        assert!(matches!(&items[1], DataItem::Str(s) if s == "a,b"));
        assert_eq!(items.len(), 3);
        assert!(matches!(&stmts[1].kind, StmtKind::Data { size: 2, .. }));
        assert!(
            matches!(&stmts[2].kind, StmtKind::Reserve { count, fill: Some(f) } if count == "4" && f == "$ff")
        );
    }

    #[test]
    fn unknown_directive() {
        assert!(error(".frobnicate 1\n").contains("unknown directive `.frobnicate`"));
    }
}
