//! Source preprocessing: `.include`, conditional assembly, macros, `.rept`
//! loops, equates, and the parsing of each surviving line into a [`Stmt`].
//!
//! A source is processed line by line, top to bottom:
//!
//! * `.if expr` assembles its block when `expr` is non-zero; `.ifeq`,
//!   `.ifne`, `.ifgt`, `.iflt`, `.ifge` and `.ifle` compare `expr` with
//!   zero; `.ifdef name` / `.ifndef name` test whether an equate exists.
//!   `.elseif expr` and `.else` start further branches, `.endif` (or
//!   `.endc`) closes the block. The first branch whose condition holds is
//!   assembled. Every other branch is skipped unread: nothing in it is
//!   parsed, included or defined, and the conditions after the one that
//!   held are not evaluated.
//! * `.macro name [p1, p2, ...]` / `.endmacro` define a macro; a line whose
//!   first word is the macro name invokes it, with comma-separated
//!   arguments replacing the parameter names. Names are case-insensitive.
//! * `.rept N` / `.endr` repeats a block N times.
//! * `.include "file"` processes another file in place, at the moment the
//!   line is reached. A block cannot start in one file and end in another.
//! * `name = expr` (or `name equ expr`) defines an equate.
//! * `@name:` defines a local label. It belongs to the nearest label above
//!   it that is not local, its scope, and is entered in the symbol table
//!   as `scope@name`. An `@name` in an expression is rewritten the same
//!   way, so it finds the local label of its own scope.
//!
//! Conditions, repeat counts and equates are evaluated here, before any
//! label has an address. They can therefore use numbers and earlier
//! equates, but neither labels nor the location counter `*`.
//!
//! # Limits
//!
//! Source text is untrusted. The work one source can cause is bounded by
//! [`MAX_EXPANDED_LINES`] and [`MAX_EXPANDED_BYTES`], which count every
//! line read from a file and every line produced by a repeat or a macro,
//! and by the nesting limits [`MAX_BLOCK_DEPTH`], [`MAX_MACRO_DEPTH`] and
//! [`MAX_INCLUDE_DEPTH`]. Diagnostics stop at [`MAX_ERRORS`] and
//! [`MAX_WARNINGS`].

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mos65xx_core::errors::Diagnostic;
use mos65xx_core::tokens::{
    is_ident, is_local_name, is_symbol_name, split_args, split_label, strip_comment,
};

use crate::expr::{Lookup, eval_expr};

/// A preprocessed source line with its location.
#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    /// 1-based line number in `file`.
    pub line: usize,
    /// File the line came from (includes carry their own names).
    pub file: Arc<str>,
    /// The macro whose expansion produced the statement (the innermost
    /// one), in which case `line` is the line of the call.
    pub in_macro: Option<Arc<str>>,
}

impl Stmt {
    /// An error at this statement, naming the macro it came from.
    pub fn error(&self, message: impl Into<String>) -> Diagnostic {
        let mut message = message.into();
        if let Some(name) = &self.in_macro {
            message.push_str(&in_macro(name));
        }
        Diagnostic::error(message, &self.file, self.line)
    }
}

fn in_macro(name: &str) -> String {
    // A macro name has no length limit of its own; the diagnostics it is
    // appended to do.
    format!(
        " (in macro `{}`)",
        mos65xx_core::errors::printable(name, 64)
    )
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    /// `name:` at the start of a line.
    Label(String),
    /// An instruction: lowercase mnemonic plus its operand text.
    Ins { mnemonic: String, operands: String },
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
    /// `.a8` / `.a16` / `.i8` / `.i16`: the width of the accumulator, or
    /// of the index registers when `index` is set (65816).
    Width { index: bool, wide: bool },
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
/// Nesting limit for conditionals, repeats, macro calls and includes
/// taken together. Processing is recursive, so this bounds the stack.
pub const MAX_BLOCK_DEPTH: usize = 64;
/// Upper bound on the lines a source may amount to: its own lines, the
/// lines of every file it includes, and every line a repeat or a macro
/// produces. Each repeat iteration, macro call and include counts as at
/// least one line, so none of them is free.
pub const MAX_EXPANDED_LINES: usize = 1_000_000;
/// Upper bound on the text those lines may amount to, in bytes.
pub const MAX_EXPANDED_BYTES: usize = 32 << 20;
/// Errors reported before the run gives up. A source that is wrong in a
/// loop would otherwise produce a diagnostic per expanded line.
pub const MAX_ERRORS: usize = 100;
/// Warnings reported before further ones are dropped.
pub const MAX_WARNINGS: usize = 100;
/// Size of the 65xx address space, and so of the largest program.
pub const ADDRESS_SPACE: usize = 0x1_0000;
/// Diagnostic for a program that cannot fit the address space.
pub const PROGRAM_TOO_LARGE: &str = "the program emits more than 64K bytes";
/// Final diagnostic of a run that hit [`MAX_ERRORS`].
pub const TOO_MANY_ERRORS: &str = "too many errors, giving up";

/// One source line: where it came from and its comment-free, trimmed,
/// non-empty text.
struct Line {
    file: Arc<str>,
    no: usize,
    text: String,
    /// Offset in `text` of the statement that follows the label.
    stmt_at: usize,
    /// Lowercased first word of the statement: its directive or mnemonic.
    word: String,
}

impl Line {
    fn new(file: &Arc<str>, no: usize, raw: &str) -> Option<Line> {
        let text = strip_comment(raw).trim();
        if text.is_empty() {
            return None;
        }
        let (_, stmt) = split_label(text);
        Some(Line {
            file: Arc::clone(file),
            no,
            text: text.to_string(),
            stmt_at: text.len() - stmt.len(),
            word: first_word(stmt).to_ascii_lowercase(),
        })
    }

    fn label(&self) -> Option<&str> {
        split_label(&self.text).0
    }

    /// The line without its label.
    fn stmt(&self) -> &str {
        &self.text[self.stmt_at..]
    }

    /// The statement without its first word.
    fn args(&self) -> &str {
        self.stmt()[first_word(self.stmt()).len()..].trim()
    }
}

/// Split a source file into lines. A leading byte-order mark is not text.
fn lines_of(source: &str, file: &Arc<str>) -> Vec<Line> {
    source
        .strip_prefix('\u{feff}')
        .unwrap_or(source)
        .lines()
        .enumerate()
        .filter_map(|(i, raw)| Line::new(file, i + 1, raw))
        // One line more than the budget allows is enough for the budget
        // to refuse the file. Holding every line of a file of very short
        // lines would take a multiple of the file's size.
        .take(MAX_EXPANDED_LINES + 1)
        .collect()
}

struct Macro {
    /// Parameter names with their positions. A map, so that neither a call
    /// nor the substitution of a body word depends on how many there are.
    params: HashMap<String, usize>,
    /// Body lines as written (comment-free), labels included.
    body: Vec<String>,
}

struct Ctx<'a> {
    include_paths: &'a [PathBuf],
    file_access: bool,
    macros: HashMap<String, Macro>,
    equ: HashMap<String, i64>,
    /// Lines of the files included so far, by the path that identifies
    /// the file and the directory it was found in, so that an include in
    /// a loop reads its file once.
    includes: HashMap<(PathBuf, PathBuf), Include>,
    /// Where an include, by including file and name as written, was found:
    /// the path to read and the path that identifies the file. Searching
    /// costs system calls, which an include in a loop must not repeat.
    found: HashMap<(Arc<str>, String), (PathBuf, PathBuf)>,
    diags: Vec<Diagnostic>,
    errors: usize,
    warnings: usize,
    /// Lines and bytes charged against the expansion budget.
    lines: usize,
    bytes: usize,
    exhausted: bool,
    /// Bytes the statements so far emit at the very least.
    emitted: usize,
    blocks: usize,
    include_depth: usize,
    /// Names of the macros being expanded, innermost last.
    expanding: Vec<String>,
    /// The last label that was not local: the scope of local labels.
    scope: String,
    /// The files read by `.include`, each once, as their canonical paths.
    read: Vec<PathBuf>,
}

impl Ctx<'_> {
    fn error(&mut self, msg: impl Into<String>, at: &Line) {
        self.errors += 1;
        if self.errors > MAX_ERRORS {
            return;
        }
        let mut msg = msg.into();
        if let Some(name) = self.expanding.last() {
            msg.push_str(&in_macro(name));
        }
        self.diags.push(Diagnostic::error(msg, &at.file, at.no));
        if self.errors == MAX_ERRORS {
            self.diags
                .push(Diagnostic::error(TOO_MANY_ERRORS, &at.file, at.no));
        }
    }

    fn warning(&mut self, msg: &str, at: &Line) {
        self.warnings += 1;
        let msg = match self.warnings.cmp(&MAX_WARNINGS) {
            std::cmp::Ordering::Less => msg,
            std::cmp::Ordering::Equal => "too many warnings, further ones are not shown",
            std::cmp::Ordering::Greater => return,
        };
        self.diags.push(Diagnostic::warning(msg, &at.file, at.no));
    }

    /// Whether processing should stop: the error limit or the expansion
    /// budget is reached.
    fn gave_up(&self) -> bool {
        self.errors >= MAX_ERRORS || self.exhausted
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

    /// Bytes left in the expansion budget.
    fn bytes_left(&self) -> usize {
        MAX_EXPANDED_BYTES.saturating_sub(self.bytes)
    }

    /// Charge lines and bytes against the expansion budget; `false` (with
    /// a diagnostic, once) when it is exhausted.
    fn spend(&mut self, lines: usize, bytes: usize, at: &Line) -> bool {
        self.lines = self.lines.saturating_add(lines);
        self.bytes = self.bytes.saturating_add(bytes);
        if self.lines <= MAX_EXPANDED_LINES && self.bytes <= MAX_EXPANDED_BYTES {
            return true;
        }
        if !self.exhausted {
            self.error(
                format!(
                    "the source expands to more than {MAX_EXPANDED_LINES} lines or {} MiB",
                    MAX_EXPANDED_BYTES >> 20
                ),
                at,
            );
            self.exhausted = true;
        }
        false
    }

    /// `expr` with its local label references (`@name`) prefixed by the
    /// current scope. The scope is repeated once per reference, so the
    /// added text is charged against the expansion budget. Once the budget
    /// is gone nothing is rewritten any more: the run has failed, and the
    /// values still to come on the same line must not each try again.
    fn qualify(&mut self, expr: &str, at: &Line) -> String {
        if self.scope.is_empty() || self.exhausted || !expr.contains('@') {
            return expr.to_string();
        }
        let qualified = qualify(expr, &self.scope, expr.len() + self.bytes_left());
        let grown = qualified
            .as_ref()
            .map_or(usize::MAX, |q| q.len() - expr.len());
        self.spend(0, grown, at);
        qualified.unwrap_or_else(|| expr.to_string())
    }
}

/// Prefix every local label reference in `expr` with `scope`. An `@` in a
/// character literal, or one that continues a name (`main@loop`), is not a
/// reference. `None` when the result would exceed `limit` bytes.
fn qualify(expr: &str, scope: &str, limit: usize) -> Option<String> {
    let mut out = String::with_capacity(expr.len());
    let mut in_name = false;
    let mut chars = expr.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\'' && expr.as_bytes().get(i + 2) == Some(&b'\'') {
            // A character literal. What stands between two quotes that are
            // two bytes apart is one byte, so these are three characters.
            out.push_str(&expr[i..i + 3]);
            chars.nth(1);
            in_name = false;
        } else {
            if c == '@' && !in_name {
                out.push_str(scope);
            }
            in_name = c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@');
            out.push(c);
        }
        if out.len() > limit {
            return None;
        }
    }
    Some(out)
}

/// Preprocess `source` (main file `main_name`) into statements.
///
/// Returns the statement list and the equate table, which the assembler
/// copies into its symbol table before pass 1. Diagnostics are appended to
/// `diags`; any error fails the call. With `file_access` off, `.include`
/// is an error and no file is touched.
pub(crate) fn preprocess(
    source: &str,
    main_name: &str,
    include_paths: &[PathBuf],
    file_access: bool,
    diags: &mut Vec<Diagnostic>,
    read: &mut Vec<PathBuf>,
) -> Result<(Vec<Stmt>, HashMap<String, i64>), ()> {
    let mut ctx = Ctx {
        include_paths,
        file_access,
        macros: HashMap::new(),
        equ: HashMap::new(),
        includes: HashMap::new(),
        found: HashMap::new(),
        diags: Vec::new(),
        errors: 0,
        warnings: 0,
        lines: 0,
        bytes: 0,
        exhausted: false,
        emitted: 0,
        blocks: 0,
        include_depth: 0,
        expanding: Vec::new(),
        scope: String::new(),
        read: Vec::new(),
    };

    let lines = lines_of(source, &Arc::from(main_name));
    let mut stmts = Vec::new();
    if let Some(first) = lines.first()
        && ctx.spend(lines.len(), source.len(), first)
    {
        process_block(&lines, &mut ctx, &mut stmts);
    }
    diags.append(&mut ctx.diags);
    if ctx.errors > 0 {
        return Err(());
    }
    read.append(&mut ctx.read);
    Ok((stmts, ctx.equ))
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
        if line.word == close {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        } else if line.word == open {
            depth += 1;
        }
    }
    None
}

/// Define the label a line starts with, if it has one.
fn define_label(line: &Line, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    if let Some(name) = line.label() {
        if name.starts_with('@') {
            if ctx.scope.is_empty() {
                // It would be stored under a name no reference written
                // below the first label could spell.
                ctx.error(
                    format!("local label `{name}` has no label above it to belong to"),
                    line,
                );
            // The name is stored with its scope in front, which costs the
            // scope's length once more.
            } else if ctx.spend(0, ctx.scope.len(), line) {
                let name = format!("{}{name}", ctx.scope);
                push_stmt(stmts, line, StmtKind::Label(name));
            }
        } else if is_symbol_name(name) {
            ctx.scope = name.to_string();
            push_stmt(stmts, line, StmtKind::Label(name.to_string()));
        } else {
            ctx.error(reserved(name), line);
        }
    }
}

fn reserved(name: &str) -> String {
    format!("`{name}` is a reserved word and cannot name a symbol")
}

/// Require a line that only structures a block (`.else`, `.endif`, ...) to
/// carry neither a label nor arguments.
fn bare(line: &Line, ctx: &mut Ctx) {
    if line.label().is_some() {
        ctx.error(format!("`{}` cannot carry a label", line.word), line);
    } else if !line.args().is_empty() {
        ctx.error(format!("unexpected text after `{}`", line.word), line);
    }
}

/// Process a sequence of lines in which every block is complete.
fn process_block(lines: &[Line], ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    let mut i = 0;
    while i < lines.len() && !ctx.gave_up() {
        let line = &lines[i];
        i = match line.word.as_str() {
            w if opens_conditional(w) => handle_if(lines, i, ctx, stmts),
            ".rept" => handle_rept(lines, i, ctx, stmts),
            ".macro" => handle_macro_def(lines, i, ctx),
            ".include" => {
                handle_include(line, ctx, stmts);
                i + 1
            }
            ".else" | ".elseif" | ".endc" | ".endif" | ".endmacro" | ".endr" => {
                ctx.error(
                    format!("`{}` without a matching opening directive", line.word),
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

/// Process the lines of a block one nesting level down. At the nesting
/// limit the block is reported and skipped.
fn nested(lines: &[Line], at: &Line, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    if ctx.blocks == MAX_BLOCK_DEPTH {
        ctx.error(
            format!("blocks nested deeper than {MAX_BLOCK_DEPTH} levels"),
            at,
        );
        return;
    }
    ctx.blocks += 1;
    process_block(lines, ctx, stmts);
    ctx.blocks -= 1;
}

/// Handle the conditional block opening at `lines[i]`; returns the index
/// of the line after it. Only the first branch whose condition holds is
/// read.
fn handle_if(lines: &[Line], i: usize, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) -> usize {
    let line = &lines[i];
    define_label(line, ctx, stmts);

    let mut depth = 0usize;
    // The line each branch starts with: the `.if`, then every `.elseif`
    // and the `.else` of this conditional.
    let mut branches = vec![i];
    let mut has_else = false;
    let mut end_at = None;
    for (j, l) in lines.iter().enumerate().skip(i + 1) {
        let word = l.word.as_str();
        if closes_conditional(word) {
            if depth == 0 {
                end_at = Some(j);
                break;
            }
            depth -= 1;
        } else if opens_conditional(word) {
            depth += 1;
        } else if depth == 0 && word.starts_with(".else") {
            if word != ".else" && word != ".elseif" {
                ctx.error(format!("unknown directive `{word}`"), l);
            } else if has_else {
                let message = match word {
                    ".else" => "a second `.else` in the same conditional",
                    _ => "`.elseif` after the `.else` of the same conditional",
                };
                ctx.error(message, l);
            } else {
                if word == ".else" {
                    bare(l, ctx);
                    has_else = true;
                } else if l.label().is_some() {
                    ctx.error("`.elseif` cannot carry a label", l);
                } else if l.args().is_empty() {
                    ctx.error("`.elseif` needs a condition", l);
                }
                branches.push(j);
            }
        }
    }
    let Some(end_at) = end_at else {
        ctx.error(format!("`{}` without a matching .endif", line.word), line);
        return lines.len();
    };
    bare(&lines[end_at], ctx);

    branches.push(end_at);
    // No branch at all is an empty block: it still is a nesting level, so
    // that the limit does not depend on the value of a condition.
    let body = branches
        .windows(2)
        .find(|b| lines[b[0]].word == ".else" || eval_condition(&lines[b[0]], ctx))
        .map_or(&lines[end_at..end_at], |b| &lines[b[0] + 1..b[1]]);
    nested(body, line, ctx, stmts);
    end_at + 1
}

/// Evaluate the condition of an `.if`-family directive. A condition that
/// cannot be evaluated is reported and counts as false.
fn eval_condition(line: &Line, ctx: &mut Ctx) -> bool {
    let word = line.word.as_str();
    let arg = line.args();
    if word == ".elseif" && arg.is_empty() {
        // Reported when the conditional was laid out.
        return false;
    }
    let test: fn(i64) -> bool = match word {
        ".ifdef" | ".ifndef" => {
            if !is_ident(arg) {
                ctx.error(format!("`{word}` needs a symbol name"), line);
                return false;
            }
            return ctx.equ.contains_key(arg) == (word == ".ifdef");
        }
        ".if" | ".ifne" | ".elseif" => |v| v != 0,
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
    let Some(end) = find_end(lines, i + 1, ".macro", ".endmacro") else {
        ctx.error(".macro without a matching .endmacro", line);
        return lines.len();
    };
    bare(&lines[end], ctx);
    if line.label().is_some() {
        ctx.error("`.macro` cannot carry a label", line);
    }
    // The name ends at the first blank or comma; the rest is parameters.
    let decl = line.args();
    let (name, params) = decl
        .split_once(|c: char| c == ',' || c.is_whitespace())
        .unwrap_or((decl, ""));
    let name = name.to_ascii_lowercase();
    let params = params.trim();
    let names = split_args(params.strip_prefix(',').unwrap_or(params));
    // Checked one by one before anything is allocated for them: a line of
    // nothing but commas is millions of empty names.
    let mut params: HashMap<String, usize> = HashMap::new();
    let mut valid = is_ident(&name);
    for (position, param) in names.iter().enumerate() {
        if !valid {
            break;
        }
        // A parameter named like a register would replace the register
        // in the body: `asl a` would become `asl $10`.
        let register = ["x", "y", "s"]
            .iter()
            .any(|r| param.eq_ignore_ascii_case(r));
        valid = is_symbol_name(param)
            && !register
            && params.insert(param.to_string(), position).is_none();
    }
    if !valid {
        ctx.error(
            ".macro needs a name and distinct symbol names as parameters (not `a`, `x`, `y`, `s` or `equ`)",
            line,
        );
        return end + 1;
    }
    let body = lines[i + 1..end].iter().map(|l| l.text.clone()).collect();
    if ctx
        .macros
        .insert(name.clone(), Macro { params, body })
        .is_some()
    {
        ctx.error(format!("macro `{name}` is already defined"), line);
    }
    end + 1
}

/// `.rept N` ... `.endr`: process the body N times. Returns the index of
/// the line after the block.
fn handle_rept(lines: &[Line], i: usize, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) -> usize {
    let line = &lines[i];
    define_label(line, ctx, stmts);
    let Some(end) = find_end(lines, i + 1, ".rept", ".endr") else {
        ctx.error(".rept without a matching .endr", line);
        return lines.len();
    };
    bare(&lines[end], ctx);
    let body = &lines[i + 1..end];
    match ctx.eval(line.args(), line) {
        Some(count @ 0..=1_000_000) => {
            let count = count as usize;
            let bytes: usize = body.iter().map(|l| l.text.len()).sum();
            // An iteration costs at least one line, so that repeating an
            // empty body is not free.
            let lines = body.len().max(1).saturating_mul(count);
            if ctx.spend(lines, bytes.saturating_mul(count), line) {
                for _ in 0..count {
                    if ctx.gave_up() {
                        break;
                    }
                    nested(body, line, ctx, stmts);
                }
            }
        }
        Some(count) => ctx.error(format!(".rept count out of range: {count}"), line),
        None => {}
    }
    end + 1
}

/// `.include "file"`: process the file's lines in place.
fn handle_include(line: &Line, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    define_label(line, ctx, stmts);
    let name = strip_quotes(line.args());
    if name.is_empty() {
        ctx.error(".include needs a file name", line);
        return;
    }
    if !ctx.file_access {
        ctx.error(".include: file access is disabled", line);
        return;
    }
    if ctx.include_depth == MAX_INCLUDE_DEPTH {
        ctx.error(
            format!(".include nested deeper than {MAX_INCLUDE_DEPTH} levels"),
            line,
        );
        return;
    }
    let spelled = (Arc::clone(&line.file), name.to_string());
    let found = match ctx.found.get(&spelled) {
        Some(found) => Some(found.clone()),
        None => find_include(name, &line.file, ctx.include_paths),
    };
    let Some((path, key)) = found else {
        ctx.error(
            format!("include file not found as a regular file: `{name}`"),
            line,
        );
        return;
    };
    ctx.found.insert(spelled, (path.clone(), key.clone()));
    // The cache is keyed by the file and the directory it was found in,
    // not by how it was spelled: `x.inc`, `./x.inc` and `././x.inc` read
    // it once, while the same file reached through links in two
    // directories finds its own includes next to each.
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let cached = (key, dir);
    let include = match ctx.includes.get(&cached) {
        Some(include) => include.clone(),
        None => match load_include(&path, ctx.bytes_left()) {
            Ok(include) => {
                if !ctx.read.contains(&cached.0) {
                    ctx.read.push(cached.0.clone());
                }
                ctx.includes.insert(cached, include.clone());
                include
            }
            Err(e) => {
                ctx.error(e, line);
                return;
            }
        },
    };
    // Every include costs the file as it is, comments and blank lines
    // included: they are text the run had to read.
    if ctx.spend(include.raw_lines.max(1), include.raw_bytes, line) {
        ctx.include_depth += 1;
        nested(&include.lines, line, ctx, stmts);
        ctx.include_depth -= 1;
    }
}

/// An included file: its lines, and the lines and bytes it has as read.
#[derive(Clone)]
struct Include {
    lines: Arc<[Line]>,
    raw_lines: usize,
    raw_bytes: usize,
}

/// Find an include file: next to the including file, then as given, then
/// in each `-I` directory. Only regular files qualify. Returns the path to
/// read and the path that identifies the file.
fn find_include(name: &str, from: &str, include_paths: &[PathBuf]) -> Option<(PathBuf, PathBuf)> {
    let dir = Path::new(from)
        .parent()
        .filter(|p| !p.as_os_str().is_empty());
    let path = dir
        .map(|d| d.join(name))
        .into_iter()
        .chain(std::iter::once(PathBuf::from(name)))
        .chain(include_paths.iter().map(|p| p.join(name)))
        .find(|candidate| candidate.is_file())?;
    let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    Some((path, key))
}

/// Read an include file of at most `limit` bytes.
fn load_include(path: &Path, limit: usize) -> Result<Include, String> {
    let text = read_text(path, limit)
        .map_err(|e| format!("cannot read include `{}`: {e}", path.display()))?;
    let file: Arc<str> = Arc::from(path.to_string_lossy().as_ref());
    Ok(Include {
        lines: lines_of(&text, &file).into(),
        raw_lines: text.lines().count(),
        raw_bytes: text.len(),
    })
}

/// Read a text file of at most `limit` bytes.
fn read_text(path: &Path, limit: usize) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err("the file exceeds the remaining source size budget".to_string());
    }
    decode_source(bytes)
}

/// Decode source text, naming the line of the first byte that is not
/// valid UTF-8.
pub fn decode_source(bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|e| {
        let valid = e.utf8_error().valid_up_to();
        let line = 1 + e.as_bytes()[..valid]
            .iter()
            .filter(|b| **b == b'\n')
            .count();
        format!("line {line} is not valid UTF-8")
    })
}

/// Emit the statements of one ordinary line: an optional label, then an
/// equate, a macro call, a directive or an instruction.
fn emit_line(line: &Line, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    define_label(line, ctx, stmts);
    let stmt = line.stmt();
    if stmt.is_empty() {
        return;
    }
    let word = line.word.as_str();
    let args = line.args();

    if let Some((name, value)) = split_equate(stmt) {
        if name == "*" {
            let value = ctx.qualify(value, line);
            push_stmt(stmts, line, StmtKind::Org(value));
        } else if name.starts_with('@') {
            ctx.error(format!("an equate cannot be a local label: `{name}`"), line);
        } else if !is_symbol_name(name) {
            ctx.error(reserved(name), line);
        } else if let Some(v) = ctx.eval(value, line)
            && ctx.equ.insert(name.to_string(), v).is_some()
        {
            ctx.error(format!("symbol `{name}` is already defined"), line);
        }
        return;
    }
    if ctx.macros.contains_key(word) {
        invoke_macro(word, args, line, ctx, stmts);
        return;
    }

    let kind = match word {
        ".org" => Some(StmtKind::Org(ctx.qualify(args, line))),
        ".setcpu" => Some(StmtKind::SetCpu(strip_quotes(args).to_string())),
        ".byte" | ".dc.b" => data(1, line, ctx),
        ".word" | ".dw" | ".dc.w" => data(2, line, ctx),
        ".faraddr" => data(3, line, ctx),
        ".long" | ".dc.l" => data(4, line, ctx),
        ".a8" | ".a16" | ".i8" | ".i16" if args.is_empty() => Some(StmtKind::Width {
            index: word.starts_with(".i"),
            wide: word.ends_with("16"),
        }),
        ".a8" | ".a16" | ".i8" | ".i16" => {
            ctx.error(format!("unexpected text after `{word}`"), line);
            None
        }
        ".ds" | ".block" => match split_args(args).as_slice() {
            [count] => Some(StmtKind::Reserve {
                count: ctx.qualify(count, line),
                fill: None,
            }),
            [count, fill] => Some(StmtKind::Reserve {
                count: ctx.qualify(count, line),
                fill: Some(ctx.qualify(fill, line)),
            }),
            _ => {
                ctx.error(
                    format!("`{word}` takes a count and an optional fill value"),
                    line,
                );
                None
            }
        },
        ".incbin" => Some(StmtKind::IncBin(strip_quotes(args).to_string())),
        ".warn" => {
            ctx.warning(strip_quotes(args), line);
            None
        }
        ".error" => {
            ctx.error(strip_quotes(args), line);
            None
        }
        w if w.starts_with('.') => {
            ctx.error(format!("unknown directive `{w}`"), line);
            None
        }
        _ => Some(StmtKind::Ins {
            mnemonic: word.to_string(),
            operands: ctx.qualify(args, line),
        }),
    };
    let Some(kind) = kind else {
        return;
    };
    // No program is larger than the address space. Stopping here, rather
    // than in the assembler's layout pass, keeps a source of nothing but
    // data from being turned into millions of statements first.
    ctx.emitted += match &kind {
        StmtKind::Ins { .. } => 1,
        StmtKind::Data { size, items } => items
            .iter()
            .map(|item| match item {
                DataItem::Expr(_) => usize::from(*size),
                DataItem::Str(text) => text.len(),
            })
            .sum(),
        _ => 0,
    };
    if ctx.emitted > ADDRESS_SPACE {
        ctx.error(PROGRAM_TOO_LARGE, line);
        ctx.exhausted = true;
        return;
    }
    push_stmt(stmts, line, kind);
}

/// Expand one macro call and process the resulting lines, which keep the
/// location of the call.
fn invoke_macro(name: &str, args_text: &str, at: &Line, ctx: &mut Ctx, stmts: &mut Vec<Stmt>) {
    if ctx.expanding.len() == MAX_MACRO_DEPTH {
        ctx.error(
            format!("macro `{name}`: expansion nested deeper than {MAX_MACRO_DEPTH} levels"),
            at,
        );
        return;
    }
    let m = &ctx.macros[name];
    let args = split_args(args_text);
    if args.len() > m.params.len() {
        let message = format!(
            "macro `{name}`: {} argument(s), takes at most {}",
            args.len(),
            m.params.len()
        );
        ctx.error(message, at);
        return;
    }
    // Substitution can multiply text (an argument used twice, passed down
    // again), so it stops as soon as the budget cannot pay for it.
    let budget = ctx.bytes_left();
    let mut bytes = 0usize;
    let mut lines = Vec::with_capacity(m.body.len());
    let mut fits = true;
    for raw in &m.body {
        match substitute(raw, &m.params, &args, budget - bytes) {
            Some(text) => {
                bytes += text.len();
                lines.extend(Line::new(&at.file, at.no, &text));
            }
            None => {
                fits = false;
                break;
            }
        }
    }
    // A call costs at least one line, so that an empty macro is not free.
    let cost = if fits { bytes } else { usize::MAX };
    if ctx.spend(m.body.len().max(1), cost, at) {
        let first = stmts.len();
        ctx.expanding.push(name.to_string());
        nested(&lines, at, ctx, stmts);
        ctx.expanding.pop();
        // An inner call has marked its statements already; the rest of
        // what this call produced is this macro's.
        let name: Arc<str> = Arc::from(name);
        for stmt in &mut stmts[first..] {
            stmt.in_macro.get_or_insert_with(|| Arc::clone(&name));
        }
    }
}

/// Replace every parameter that appears in `body` as a whole identifier
/// with its argument; a parameter without an argument is replaced by
/// nothing. Strings, character literals, number literals, directive names
/// and local labels are copied unchanged. `None` when the result would
/// exceed `limit` bytes.
fn substitute(
    body: &str,
    params: &HashMap<String, usize>,
    args: &[&str],
    limit: usize,
) -> Option<String> {
    let bytes = body.as_bytes();
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    let run = |from: usize, keep: &dyn Fn(u8) -> bool| {
        from + bytes[from..].iter().take_while(|b| keep(**b)).count()
    };
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let b = bytes[i];
        let mut replacement = None;
        if b == b'"' {
            // A string: up to and including its closing quote.
            i = (run(i + 1, &|b| b != b'"') + 1).min(bytes.len());
        } else if b == b'\'' && bytes.get(i + 2) == Some(&b'\'') {
            i += 3;
        } else if b == b'$' || b.is_ascii_digit() {
            // A number literal, with any radix prefix or digits it has.
            i = run(i + 1, &ident);
        } else if b == b'%' {
            i = run(i + 1, &|b| b == b'0' || b == b'1');
        } else if b == b'.' || b == b'@' {
            // A directive name or a local label.
            i = run(i + 1, &ident);
        } else if b.is_ascii_alphabetic() || b == b'_' {
            i = run(i + 1, &ident);
            // `z:` and `f:` after something on the line are size prefixes
            // of an operand (`lda f:$1234`), not parameters; at the start
            // of a line, `f:` is a label.
            let line_start = body[..start].rfind('\n').map_or(0, |n| n + 1);
            let prefix = matches!(&body[start..i], "z" | "Z" | "f" | "F")
                && bytes.get(i) == Some(&b':')
                && !body[line_start..start].trim().is_empty();
            replacement = params
                .get(&body[start..i])
                .filter(|_| !prefix)
                .map(|position| args.get(*position).copied().unwrap_or(""));
        } else {
            // Any other character, whatever its encoded length.
            i += body[i..].chars().next().map_or(1, char::len_utf8);
        }
        out.push_str(replacement.unwrap_or(&body[start..i]));
        if out.len() > limit {
            return None;
        }
    }
    Some(out)
}

/// Split `name = expr` / `name equ expr` / `* = expr` into `(name, expr)`.
fn split_equate(text: &str) -> Option<(&str, &str)> {
    if let Some((lhs, rhs)) = text.split_once('=') {
        let lhs = lhs.trim();
        if lhs == "*" || is_ident(lhs) || is_local_name(lhs) {
            return Some((lhs, rhs.trim()));
        }
    }
    let name = first_word(text);
    let rest = text[name.len()..].trim_start();
    let sep = first_word(rest);
    let value = rest[sep.len()..].trim();
    // Without a value this is an instruction with an operand, which names
    // no symbol (`equ` is reserved) and is reported as such.
    let named = is_ident(name) || is_local_name(name);
    (named && sep.eq_ignore_ascii_case("equ") && !value.is_empty()).then_some((name, value))
}

fn push_stmt(stmts: &mut Vec<Stmt>, line: &Line, kind: StmtKind) {
    stmts.push(Stmt {
        kind,
        line: line.no,
        file: Arc::clone(&line.file),
        in_macro: None,
    });
}

/// Parse a data directive: comma-separated expressions and, for bytes,
/// double-quoted strings.
fn data(size: u8, line: &Line, ctx: &mut Ctx) -> Option<StmtKind> {
    // More values than the address space has bytes, on a single line: say
    // so before building a list of them. (A comma inside a string counts
    // too, and stands for a byte just the same.)
    if line.args().bytes().filter(|b| *b == b',').count() >= ADDRESS_SPACE {
        ctx.error(PROGRAM_TOO_LARGE, line);
        ctx.exhausted = true;
        return None;
    }
    let mut items: Vec<DataItem> = split_args(line.args())
        .into_iter()
        .map(DataItem::from_text)
        .collect();
    for item in &mut items {
        if let DataItem::Expr(text) = item {
            *text = ctx.qualify(text, line);
        }
    }
    if items.is_empty() {
        ctx.error(format!("`{}` needs at least one value", line.word), line);
        return None;
    }
    if size != 1 && items.iter().any(|i| matches!(i, DataItem::Str(_))) {
        ctx.error(
            format!("`{}` takes numbers; a string belongs in `.byte`", line.word),
            line,
        );
        return None;
    }
    Some(StmtKind::Data { size, items })
}

impl DataItem {
    fn from_text(t: &str) -> Self {
        // One pair of quotes around text without quotes; anything else is
        // left to the expression parser, which rejects it.
        match t.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
            Some(inner) if !inner.contains('"') => DataItem::Str(inner.to_string()),
            _ => DataItem::Expr(t.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Parsed = (Vec<Stmt>, HashMap<String, i64>);

    fn run(src: &str) -> Result<Parsed, Vec<String>> {
        let mut diags = vec![];
        preprocess(src, "test.s", &[], false, &mut diags, &mut Vec::new()).map_err(|()| {
            assert!(!diags.is_empty(), "failure without a diagnostic");
            diags.into_iter().map(|d| d.message).collect()
        })
    }

    /// The statements a source expands to, one string each.
    fn code(src: &str) -> Vec<String> {
        let (stmts, _) = run(src).unwrap_or_else(|e| panic!("{e:?}"));
        stmts
            .iter()
            .map(|st| match &st.kind {
                StmtKind::Ins { mnemonic, operands } => {
                    format!("{mnemonic} {operands}").trim().to_string()
                }
                StmtKind::Label(name) => format!("{name}:"),
                StmtKind::Data { size, items } => format!(".data{size} x{}", items.len()),
                StmtKind::Org(e) => format!(".org {e}"),
                other => format!("{other:?}"),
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
            ["start:", "lda #$12", "nop", "loop:", "bra loop"]
        );
        assert_eq!(code("LDA ($12), Y ; c\n"), ["lda ($12), Y"]);
        assert_eq!(code("\u{feff}start: nop\n"), ["start:", "nop"]);
        // Reserved words name no symbol, as a label or as an equate.
        for src in ["a: nop", "A = 5", "equ: nop", "EQU = 5", "a equ 5"] {
            let e = run(&format!("{src}\n")).unwrap_err();
            assert!(
                e.iter().any(|e| e.contains("reserved word")),
                "{src}: {e:?}"
            );
        }
        // An operand spelled like the keyword is an operand (of a symbol
        // that cannot exist), not half an equate.
        assert_eq!(code("bne equ\n"), ["bne equ"]);
        assert!(error("x equ equ\n").contains("undefined symbol `equ`"));
    }

    #[test]
    fn conditionals() {
        let pick = |cond: &str| code(&format!("a1 = 1\nz = 0\n{cond}\nnop\n.else\nrts\n.endif\n"));
        for taken in [
            ".if a1",
            ".ifne a1",
            ".ifeq z",
            ".ifgt a1",
            ".ifge z",
            ".ifle z",
            ".iflt 0-a1",
        ] {
            assert_eq!(pick(taken), ["nop"], "{taken}");
        }
        for skipped in [
            ".if z", ".ifne z", ".ifeq a1", ".ifgt z", ".iflt a1", ".ifle a1",
        ] {
            assert_eq!(pick(skipped), ["rts"], "{skipped}");
        }
        assert_eq!(pick(".ifdef a1"), ["nop"]);
        assert_eq!(pick(".ifdef nope"), ["rts"]);
        assert_eq!(pick(".ifndef nope"), ["nop"]);
        assert_eq!(pick(".if 2 * 3 - 6"), ["rts"]);
        // A label in front of the opening directive is defined either way.
        assert_eq!(code("top: .if 0\nnop\n.endif\nrts\n"), ["top:", "rts"]);
    }

    #[test]
    fn skipped_branches_are_not_read() {
        let src = ".if 0\n.if 1\nnop\n.else\nbrk\n.endif\n.else\nrts\n.endif\nclc\n";
        assert_eq!(code(src), ["rts", "clc"]);
        assert_eq!(code(".if 0\n.bogus\nx = 1 +\n.endc\nnop\n"), ["nop"]);
        // Not even an include is touched (file access is off in tests).
        assert_eq!(
            code(".if 0\n.include \"missing.s\"\n.endif\nnop\n"),
            ["nop"]
        );
        assert!(error(".if 1\n.include \"missing.s\"\n.endif\n").contains("file access"));
    }

    #[test]
    fn conditional_structure_errors() {
        assert!(error(".if 1\nnop\n").contains("without a matching .endif"));
        assert!(error(".endif\n").contains("without a matching opening"));
        assert!(error(".else\n").contains("without a matching opening"));
        assert!(error(".ifxx 1\n.endif\n").contains("unknown directive"));
        assert!(error(".if nope\n.endif\n").contains("undefined symbol"));
        assert!(error(".if *\n.endif\n").contains("location counter"));
        // The outcome must not depend on which branch is taken.
        for cond in [".if 0", ".if 1"] {
            let e = |body: &str| error(&format!("{cond}\nnop\n{body}\n.endif\n"));
            assert!(e(".else\n.else").contains("second `.else`"), "{cond}");
            assert!(e(".else junk").contains("unexpected text"), "{cond}");
            assert!(e("lab: .else").contains("cannot carry a label"), "{cond}");
            assert!(
                e("lab: .elseif 1").contains("cannot carry a label"),
                "{cond}"
            );
            assert!(
                e(".else\n.elseif 1").contains("after the `.else`"),
                "{cond}"
            );
            assert!(
                e(".elsewhere").contains("unknown directive `.elsewhere`"),
                "{cond}"
            );
        }
        assert!(error(".elseif 1\n").contains("without a matching opening"));
        assert!(error(".if 1\n.endif junk\n").contains("unexpected text"));
    }

    #[test]
    fn elseif() {
        let pick = |a: u8, b: u8| {
            let src =
                format!(".if {a}\nnop\n.elseif {b}\nrts\n.elseif 1\nclc\n.else\nsec\n.endif\n");
            code(&src)
        };
        assert_eq!(pick(1, 1), ["nop"]);
        assert_eq!(pick(0, 1), ["rts"]);
        assert_eq!(pick(0, 0), ["clc"]);
        let none = ".if 0\nnop\n.elseif 0\nrts\n";
        assert_eq!(code(&format!("{none}.else\nsec\n.endif\n")), ["sec"]);
        assert_eq!(code(&format!("{none}.endif\nclc\n")), ["clc"]);
        // Every opening directive takes further branches.
        assert_eq!(
            code("x = 1\n.ifndef x\nnop\n.elseif x\nrts\n.endif\n"),
            ["rts"]
        );
        // A nested conditional keeps its own branches.
        let nested = ".if 0\n.if 1\n.elseif 1\n.endif\nnop\n.elseif 1\n.if 0\n.elseif 1\nrts\n.endif\n.endif\n";
        assert_eq!(code(nested), ["rts"]);
        // A condition behind the branch that was taken is not evaluated;
        // one that is reached has to be valid.
        assert_eq!(code(".if 1\nnop\n.elseif nope +\nrts\n.endif\n"), ["nop"]);
        assert!(error(".if 0\n.elseif nope\n.endif\n").contains("undefined symbol"));
        // A condition that is missing is an error wherever it stands.
        for cond in [0, 1] {
            let all = run(&format!(".if {cond}\nnop\n.elseif\nrts\n.endif\n")).unwrap_err();
            assert_eq!(all, ["`.elseif` needs a condition"], "{cond}");
        }
    }

    #[test]
    fn local_labels() {
        let src = "\
main:
@loop: dex
  bne @loop
  jmp (@loop)
  lda #'@'
  lda #<@loop+'@'
  .org @loop+1
  * = @loop
sub: lda main@loop
  bne @loop
";
        assert_eq!(
            code(src),
            [
                "main:",
                "main@loop:",
                "dex",
                "bne main@loop",
                "jmp (main@loop)",
                "lda #'@'",
                "lda #<main@loop+'@'",
                ".org main@loop+1",
                ".org main@loop",
                "sub:",
                "lda main@loop",
                "bne sub@loop",
            ]
        );
        // Data values and reservations are expressions too; a string is not.
        let (stmts, _) = run("m:\n.byte @a, \"@a\", '@'\n.ds @a, >@a\n").unwrap();
        let StmtKind::Data { items, .. } = &stmts[1].kind else {
            panic!("{:?}", stmts[1].kind)
        };
        assert!(matches!(&items[0], DataItem::Expr(e) if e == "m@a"));
        assert!(matches!(&items[1], DataItem::Str(s) if s == "@a"));
        assert!(matches!(&items[2], DataItem::Expr(e) if e == "'@'"));
        assert!(matches!(
            &stmts[2].kind,
            StmtKind::Reserve { count, fill: Some(fill) } if count == "m@a" && fill == ">m@a"
        ));
        // A label in front of a block opens a scope like any other.
        assert_eq!(code("s: .if 1\n@x: nop\n.endif\n"), ["s:", "s@x:", "nop"]);
        // A local label needs a label to belong to: without one it would
        // have a name that nothing below the first label could spell.
        assert!(error("@top: nop\nmain: bne @top\n").contains("no label above it"));
        // Neither an equate nor a qualified name can be a local label.
        for equate in ["s:\n@x = 1\n", "s:\n@x equ 1\n"] {
            assert!(error(equate).contains("an equate cannot be a local label"));
        }
        assert_eq!(code("main@x: nop\n"), ["main@x: nop"]);
        assert!(error("x: .else\n").contains("without a matching"));
    }

    #[test]
    fn local_labels_in_macros() {
        // A parameter does not replace the name of a local label, and an
        // argument can be one: it is resolved where the body ends up.
        let src = "\
.macro m loop, target
@loop: dex
  bne @loop
  lda loop
  jmp target
.endmacro
main:
  m $10, @out
@out:
";
        assert_eq!(
            code(src),
            [
                "main:",
                "main@loop:",
                "dex",
                "bne main@loop",
                "lda $10",
                "jmp main@out",
                "main@out:",
            ]
        );
    }

    #[test]
    fn local_labels_are_charged_for_their_scope() {
        // The scope is repeated in every reference and definition. Without
        // a charge, two lines could ask for the product of their lengths.
        let scope = "s".repeat(1 << 20);
        let refs = format!("{scope}:\n bne {}\n", "@x+".repeat(40) + "@x");
        assert!(error(&refs).contains("expands to more"));
        let defs: String = (0..40).map(|i| format!("@x{i}:\n")).collect();
        assert!(error(&format!("{scope}:\n{defs}")).contains("expands to more"));
        // A line of many values stops at the first one that does not fit.
        let wide = format!("{scope}:\n .byte {}\n", "@x+@x,".repeat(60_000) + "0");
        assert!(error(&wide).contains("expands to more"));
        // Within the budget both work.
        assert_eq!(code(&format!("{scope}:\n@x: bne @x\n")).len(), 3);
    }

    #[test]
    fn nesting_is_bounded() {
        let nest = |n: usize| format!("{}nop\n{}", ".if 1\n".repeat(n), ".endif\n".repeat(n));
        assert_eq!(code(&nest(MAX_BLOCK_DEPTH)), ["nop"]);
        assert!(error(&nest(MAX_BLOCK_DEPTH + 1)).contains("nested deeper"));
        // Far beyond the limit, and not taken: still no deep recursion.
        assert!(error(&nest(50_000)).contains("nested deeper"));
        // The limit does not depend on whether a branch is taken.
        for inner in [".if 0\nnop\n.endif\n", ".if 0\n.elseif 0\nnop\n.endif\n"] {
            let wrap = |n: usize| format!("{}{inner}{}", ".if 1\n".repeat(n), ".endif\n".repeat(n));
            assert!(code(&wrap(MAX_BLOCK_DEPTH - 1)).is_empty());
            assert!(error(&wrap(MAX_BLOCK_DEPTH)).contains("nested deeper"));
        }
        assert_eq!(
            code(&format!(".if 0\n{}.endif\nrts\n", nest(50_000))),
            ["rts"]
        );
    }

    #[test]
    fn macros() {
        // Both separators between the name and the first parameter.
        for decl in [
            ".macro store, p, q",
            ".macro store p, q",
            ".MACRO Store p,q",
        ] {
            let src = format!("{decl}\nsta p\nldx q\n.endmacro\nstore $12,$34\nSTORE 1,2\n");
            assert_eq!(
                code(&src),
                ["sta $12", "ldx $34", "sta 1", "ldx 2"],
                "{decl}"
            );
        }
        // Bodies take labels, conditionals and nested calls.
        let src = ".macro inner v\nlda #v\n.endmacro\n.macro outer n\n.if n\ntop: inner n\n.endif\n.endmacro\nouter 5\nouter 0\n";
        assert_eq!(code(src), ["top:", "lda #5"]);
        // A macro and an equate may share a name; `name = ...` defines.
        let src = ".macro count n\n.byte n\n.endmacro\ncount = 5\ncount 1\n";
        let (stmts, equ) = run(src).unwrap();
        assert_eq!((stmts.len(), equ["count"]), (1, 5));
    }

    #[test]
    fn macro_arguments() {
        let m2 = |call: &str| code(&format!(".macro m p, q\nlda p\nldx q\n.endmacro\n{call}\n"));
        assert_eq!(m2("m 1, 2"), ["lda 1", "ldx 2"]);
        // Empty and missing arguments are replaced by nothing, in place.
        assert_eq!(m2("m , 2"), ["lda", "ldx 2"]);
        assert_eq!(m2("m 1"), ["lda 1", "ldx"]);
        assert_eq!(m2("m"), ["lda", "ldx"]);
        // Parentheses and strings keep their commas; nothing else does.
        assert_eq!(m2("m (1+2), $d020"), ["lda (1+2)", "ldx $d020"]);
        assert_eq!(m2("m f(1,2), 3"), ["lda f(1,2)", "ldx 3"]);
        assert_eq!(
            code(".macro s t\n.byte t, 0\n.endmacro\ns \"a, b\"\n"),
            [".data1 x2"]
        );
        assert!(error(".macro m p\n.endmacro\nm 1,2\n").contains("at most 1"));
    }

    #[test]
    fn macro_substitution_respects_tokens() {
        let expand = |params: &str, body: &str, args: &str| {
            code(&format!(".macro m {params}\n{body}\n.endmacro\nm {args}\n"))
        };
        // Whole identifiers only, and dots belong to identifiers.
        assert_eq!(expand("a1", "sta $a1+a1", "7"), ["sta $a1+7"]);
        assert_eq!(expand("lo", "lda tab.lo+lo", "7"), ["lda tab.lo+7"]);
        assert_eq!(expand("p.x", "lda p.x", "7"), ["lda 7"]);
        // Literals and directive names are not identifiers.
        assert_eq!(
            expand("b", "lda #$b+0xb+%1+'b'+b", "7"),
            ["lda #$b+0xb+%1+'b'+7"]
        );
        assert_eq!(expand("byte", ".byte byte", "7"), [".data1 x1"]);
        let (stmts, _) = run(".macro m p\n.byte \"p q\", p\n.endmacro\nm 1\n").unwrap();
        let StmtKind::Data { items, .. } = &stmts[0].kind else {
            panic!("expected data")
        };
        assert!(matches!(&items[0], DataItem::Str(s) if s == "p q"));
        assert!(matches!(&items[1], DataItem::Expr(e) if e == "1"));
        // A parameter can name a label, a mnemonic or part of an operand.
        assert_eq!(
            expand("l, op", "l: op #1", "here, lda"),
            ["here:", "lda #1"]
        );
        assert_eq!(expand("p", "caf\u{e9} p", "1"), ["caf\u{e9} 1"]);
        // A size prefix in an operand stays one; at the start of a line
        // the same letters name a label.
        assert_eq!(expand("f", "lda f:f", "7"), ["lda f:7"]);
        assert_eq!(expand("z", "lda z:$12+z", "7"), ["lda z:$12+7"]);
        assert_eq!(expand("f", "f: nop", "here"), ["here:", "nop"]);
    }

    #[test]
    fn macro_errors() {
        assert!(error(".macro m\nnop\n").contains("without a matching .endmacro"));
        assert!(error(".macro\n.endmacro\n").contains("needs a name"));
        assert!(error(".macro m p, p\n.endmacro\n").contains("distinct"));
        assert!(error(".macro m 1\n.endmacro\n").contains("symbol names"));
        // A parameter named like a register would replace it in the body.
        for register in ["a", "A", "x", "y", "S", "equ"] {
            let e = error(&format!(".macro m {register}\n.endmacro\n"));
            assert!(e.contains("not `a`, `x`"), "{register}: {e}");
        }
        // Millions of empty names are refused before they are stored.
        let commas = format!(".macro m {}\n.endmacro\n", ",".repeat(1 << 20));
        assert!(error(&commas).contains("symbol names"));
        assert!(error("l: .macro m\n.endmacro\n").contains("cannot carry a label"));
        assert!(error(".macro m\n.endmacro junk\n").contains("unexpected text"));
        assert!(error(".macro m\n.endmacro\n.macro m\n.endmacro\n").contains("already defined"));
        // A macro name of any length leaves the diagnostics short.
        let long = "m".repeat(1 << 20);
        let all = run(&format!(".macro {long}\n.bogus\n.endmacro\n{long}\n")).unwrap_err();
        assert!(
            all[0].len() < 1000 && all[0].contains("(in macro `mmm"),
            "{}",
            all[0].len()
        );
        // Errors inside an expansion name the macro.
        let e = error(".macro m\n.bogus\n.endmacro\nm\n");
        assert!(
            e.contains("unknown directive `.bogus` (in macro `m`)"),
            "{e}"
        );
    }

    #[test]
    fn expansion_is_bounded() {
        // Unbounded depth.
        assert!(error(".macro m\nm\n.endmacro\nm\n").contains("nested deeper"));
        // Bounded depth, unbounded breadth: 2^32 lines without the budget.
        assert!(error(".macro m\nm\nm\n.endmacro\nm\n").contains("nested deeper"));
        // An argument that grows at every level.
        let e = error(".macro m p\nm p+p\n.endmacro\nm 1\n");
        assert!(
            e.contains("nested deeper") || e.contains("expands to more"),
            "{e}"
        );
        let e = error(".macro m p\nm p+p+p+p+p+p+p+p\n.endmacro\nm 1\n");
        assert!(e.contains("expands to more"), "{e}");
        // More lines than the budget has are not even held in memory.
        let many = "x\n".repeat(MAX_EXPANDED_LINES + 5);
        assert_eq!(
            lines_of(&many, &Arc::from("f")).len(),
            MAX_EXPANDED_LINES + 1
        );
        assert!(error(&many).contains("expands to more"));
        // Lines (of statements that emit nothing, or the size of the
        // program would end the run first).
        assert!(error(".rept 1000000\n.org 0\n.org 0\n.endr\n").contains("expands to more"));
        assert!(error(".rept 1000001\n.endr\n").contains("out of range"));
        let nested = ".rept 1000\n.rept 1000\n.org 0\n.org 0\n.endr\n.endr\n";
        assert!(error(nested).contains("expands to more"));
        // Bytes: one long line, repeated.
        let long = format!(".rept 100000\n.byte \"{}\"\n.endr\n", "A".repeat(20_000));
        assert!(error(&long).contains("expands to more"));
        // A program larger than the address space ends the run at once.
        let big = format!(".rept 200\n.byte {}\n.endr\n", "1,".repeat(999) + "1");
        assert_eq!(error(&big), PROGRAM_TOO_LARGE);
        assert_eq!(error(".rept 65537\nnop\n.endr\n"), PROGRAM_TOO_LARGE);
        let wide = format!(".byte {}1\n", "1,".repeat(ADDRESS_SPACE));
        assert_eq!(error(&wide), PROGRAM_TOO_LARGE);
        let full = format!(".byte {}1\n", "1,".repeat(ADDRESS_SPACE - 1));
        assert_eq!(code(&full), [format!(".data1 x{ADDRESS_SPACE}")]);
        assert_eq!(code(".rept 65536\nnop\n.endr\n").len(), 65536);
        // A macro with very many parameters costs no more to define or
        // to call than its text is long.
        let names: Vec<String> = (0..20_000).map(|i| format!("p{i}")).collect();
        let many = format!(
            ".macro m {}\n.endmacro\n.rept 2000\nm 1\n.endr\n",
            names.join(",")
        );
        assert!(code(&many).is_empty());
        // Iterations and calls that produce nothing are not free.
        assert!(error(".rept 1000\n.rept 1000000\n.endr\n.endr\n").contains("expands"));
        let free = ".macro m\n.endmacro\n.rept 1000\n.rept 1000\nm\nm\n.endr\n.endr\n";
        assert!(error(free).contains("expands to more"));
    }

    #[test]
    fn diagnostics_are_capped() {
        let all = run(".rept 100000\n.bogus\n.endr\n").unwrap_err();
        assert_eq!(all.len(), MAX_ERRORS + 1);
        assert_eq!(all[MAX_ERRORS], TOO_MANY_ERRORS);

        let mut diags = vec![];
        let src = ".rept 5000\n.warn \"w\"\n.endr\nnop\n";
        preprocess(src, "t.s", &[], false, &mut diags, &mut Vec::new()).unwrap();
        assert_eq!(diags.len(), MAX_WARNINGS);
        assert!(
            diags[MAX_WARNINGS - 1]
                .message
                .contains("too many warnings")
        );
    }

    #[test]
    fn rept() {
        assert_eq!(code(".rept 3\nnop\n.endr\n"), ["nop", "nop", "nop"]);
        assert_eq!(
            code(".rept 2\n.rept 2\nnop\n.endr\nrts\n.endr\n"),
            ["nop", "nop", "rts", "nop", "nop", "rts"]
        );
        assert_eq!(code(".rept 0\nnop\n.endr\nrts\n"), ["rts"]);
        assert_eq!(code("l: .rept 1\nnop\n.endr\n"), ["l:", "nop"]);
        assert!(error(".rept 2\nnop\n").contains("without a matching .endr"));
        assert!(error(".rept 2\nnop\n.endr 5\n").contains("unexpected text"));
    }

    #[test]
    fn equates() {
        let src = "x = 5\ny=x*2+1\nZ equ $10\nW  EQU\t$11\n* = $c000\n*=$c000\n";
        let (stmts, equ) = run(src).unwrap();
        assert_eq!((equ["x"], equ["y"], equ["Z"], equ["W"]), (5, 11, 16, 17));
        assert_eq!(code(src), [".org $c000", ".org $c000"]);
        assert_eq!(stmts.len(), 2);
        assert!(error("x = 1\nx = 2\n").contains("already defined"));
        assert!(error("x = * + 1\n").contains("location counter"));
        assert!(error("x = $7FFFFFFFFFFFFFFF + 1\n").contains("overflow"));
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
        assert!(error(".byte\n").contains("at least one value"));
        assert!(error(".word \"ab\"\n").contains("belongs in `.byte`"));
        assert!(error(".ds\n").contains("takes a count"));
        assert!(error(".ds 1, 2, 3\n").contains("takes a count"));
        // A malformed string is not silently taken apart.
        for bad in [".byte \"a\"\"b\"", ".byte \"a\" \"b\""] {
            let (stmts, _) = run(&format!("{bad}\n")).unwrap();
            let StmtKind::Data { items, .. } = &stmts[0].kind else {
                panic!("expected data")
            };
            assert!(matches!(&items[0], DataItem::Expr(_)), "{bad}");
        }
    }

    #[test]
    fn unknown_directive() {
        assert!(error(".frobnicate 1\n").contains("unknown directive `.frobnicate`"));
    }

    #[test]
    fn source_decoding() {
        assert_eq!(decode_source(b"nop\n".to_vec()).unwrap(), "nop\n");
        let e = decode_source(b"nop\n; caf\xe9\nrts\n".to_vec()).unwrap_err();
        assert!(e.contains("line 2"), "{e}");
    }
}
