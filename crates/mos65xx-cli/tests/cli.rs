//! Process-level tests of the two binaries: files, pipes and exit codes.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const ASM: &str = env!("CARGO_BIN_EXE_mos65xx-asm");
const DISASM: &str = env!("CARGO_BIN_EXE_mos65xx-disasm");

/// A scratch directory of its own for one test, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mos65xx-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn run(&self, tool: &str, args: &[&str]) -> Output {
        self.run_with_stdin(tool, args, b"")
    }

    fn run_with_stdin(&self, tool: &str, args: &[&str], stdin: &[u8]) -> Output {
        let mut child = Command::new(tool)
            .args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The tool may exit without reading; a closed pipe is fine then.
        let _ = child.stdin.take().unwrap().write_all(stdin);
        child.wait_with_output().unwrap()
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }

    fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn ok(out: &Output) {
    assert!(out.status.success(), "{}", stderr(out));
}

fn fails_with(out: &Output, needle: &str) {
    assert_eq!(out.status.code(), Some(1), "{}", stderr(out));
    assert!(stderr(out).contains(needle), "{}", stderr(out));
}

const PROGRAM: &str = ".org $c000\nBAUD = 115200\nstart:\n    ldx #BAUD & $ff\nloop:\n    dex\n    bne loop\n    rts\n";
const IMAGE: [u8; 6] = [0xA2, 0x00, 0xCA, 0xD0, 0xFD, 0x60];

#[test]
fn assemble_and_report() {
    let s = Scratch::new("assemble");
    s.file("prog.s", PROGRAM);
    let out = s.run(ASM, &["prog.s"]);
    ok(&out);
    assert_eq!(s.read("prog.bin"), IMAGE);
    assert!(stderr(&out).contains("Assembled 4 instructions, 6 bytes -> prog.bin"));

    // The byte count is the program's, whatever the file format.
    let out = s.run(ASM, &["prog.s", "-f", "srecord"]);
    ok(&out);
    assert!(stderr(&out).contains("4 instructions, 6 bytes -> prog.srec"));
    assert_eq!(
        String::from_utf8(s.read("prog.srec")).unwrap(),
        "S009000070726F672E739D\nS109C000A200CAD0FD609D\nS903C0003C\n"
    );
    ok(&s.run(ASM, &["prog.s", "-f", "intel-hex"]));
    assert_eq!(
        String::from_utf8(s.read("prog.hex")).unwrap(),
        ":06C00000A200CAD0FD60A1\n:00000001FF\n"
    );
}

#[test]
fn diagnostics_and_exit_code() {
    let s = Scratch::new("diagnostics");
    s.file(
        "bad.s",
        "    lda nope\n    .byte 256\n    .warn \"careful\"\n",
    );
    let out = s.run(ASM, &["bad.s"]);
    fails_with(&out, "bad.s:1: error:");
    fails_with(&out, "bad.s:2: error:");
    fails_with(&out, "bad.s:3: warning: careful");
    fails_with(&out, "2 error(s), 1 warning(s), no output written");
    assert!(!s.exists("bad.bin"));

    s.file("overlap.s", ".org $10\n    .byte 1,2\n.org $11\n    nop\n");
    fails_with(
        &s.run(ASM, &["overlap.s"]),
        "overlap.s:4: error: address $0011",
    );

    s.file("warn.s", "    .warn \"careful\"\n    nop\n");
    ok(&s.run(ASM, &["warn.s"]));
    fails_with(&s.run(ASM, &["warn.s", "--Werror"]), "treated as errors");

    s.file("empty.s", "; nothing\nX = 5\n");
    fails_with(&s.run(ASM, &["empty.s"]), "emits no bytes");
    fails_with(&s.run(ASM, &["missing.s"]), "cannot read");
    s.file("latin1.s", b"    nop\n    nop ; caf\xe9\n");
    fails_with(&s.run(ASM, &["latin1.s"]), "line 2 is not valid UTF-8");
    fails_with(&s.run(ASM, &["warn.s", "--cpu", "z80"]), "unknown CPU");
    fails_with(&s.run(ASM, &["warn.s", "--origin", "$10000"]), "16 bits");
}

#[test]
fn the_source_is_never_overwritten() {
    let s = Scratch::new("overwrite");
    let source = "    nop\n";
    for (name, args) in [
        ("prog.s", vec!["prog.s", "-o", "prog.s"]),
        ("prog.s", vec!["prog.s", "-o", "./prog.s"]),
        ("prog.s", vec!["prog.s", "-o", "out.bin", "--sym", "prog.s"]),
        // The default output name is the input's.
        ("code.bin", vec!["code.bin"]),
        ("code.hex", vec!["code.hex", "-f", "intel-hex"]),
    ] {
        s.file(name, source);
        fails_with(&s.run(ASM, &args), "overwrite the source");
        assert_eq!(s.read(name), source.as_bytes(), "{args:?}");
    }
    s.file("prog.s", source);
    let out = s.run(ASM, &["prog.s", "-o", "out.bin", "--sym", "./out.bin"]);
    fails_with(&out, "are the same file");
    // A second name for the same file is still the source.
    #[cfg(unix)]
    {
        fs::hard_link(s.0.join("prog.s"), s.0.join("alias.bin")).unwrap();
        let out = s.run(ASM, &["prog.s", "-o", "alias.bin"]);
        fails_with(&out, "overwrite the source");
        assert_eq!(s.read("prog.s"), source.as_bytes());
    }
    fails_with(&s.run(ASM, &["prog.s", "--sym", "-"]), "not `-`");
    assert!(!s.exists("-"));
}

#[test]
fn stdin_and_stdout() {
    let s = Scratch::new("pipes");
    let out = s.run_with_stdin(ASM, &["-o", "-", "-"], PROGRAM.as_bytes());
    ok(&out);
    assert_eq!(out.stdout, IMAGE);
    // The missing -o is an argument error: reported without reading.
    fails_with(&s.run(ASM, &["-"]), "requires an explicit -o");

    let out = s.run_with_stdin(DISASM, &["-a", "$c000", "-"], &IMAGE);
    ok(&out);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "c000:  ldx #$00\nLc002:\nc002:  dex\nc003:  bne Lc002\nc005:  rts\n"
    );
    let out = s.run_with_stdin(DISASM, &["-a", "$c000", "-r", "-"], &IMAGE[..2]);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "c000: a2 00  ldx #$00\n"
    );
}

#[test]
fn the_disassembler_writes_to_a_file() {
    let s = Scratch::new("output");
    s.file("prog.bin", IMAGE);
    let listing = "c000:  ldx #$00\nLc002:\nc002:  dex\nc003:  bne Lc002\nc005:  rts\n";

    let out = s.run(DISASM, &["-a", "$c000", "prog.bin", "-o", "prog.lst"]);
    ok(&out);
    assert!(out.stdout.is_empty());
    assert_eq!(s.read("prog.lst"), listing.as_bytes());
    let out = s.run(DISASM, &["-a", "$c000", "prog.bin", "-o", "-"]);
    assert_eq!(out.stdout, listing.as_bytes());

    // Source written this way assembles back to the image.
    let args = ["-a", "$c000", "--source", "prog.bin", "--output", "again.s"];
    ok(&s.run(DISASM, &args));
    ok(&s.run(ASM, &["again.s"]));
    assert_eq!(s.read("again.bin"), IMAGE);

    // Nothing the run reads is replaced, and a run that fails leaves an
    // existing output file alone.
    s.file("names.sym", "$c000 start\n");
    for args in [
        vec!["prog.bin", "-o", "./prog.bin"],
        vec!["prog.bin", "--symbols", "names.sym", "-o", "names.sym"],
    ] {
        fails_with(&s.run(DISASM, &args), "would overwrite the input");
    }
    #[cfg(unix)]
    {
        fs::hard_link(s.0.join("prog.bin"), s.0.join("alias.lst")).unwrap();
        let out = s.run(DISASM, &["prog.bin", "-o", "alias.lst"]);
        fails_with(&out, "would overwrite the input");
    }
    assert_eq!(s.read("prog.bin"), IMAGE);
    assert_eq!(s.read("names.sym"), b"$c000 start\n");
    let out = s.run(DISASM, &["-c", "z80", "prog.bin", "-o", "prog.lst"]);
    fails_with(&out, "unknown CPU");
    assert_eq!(s.read("prog.lst"), listing.as_bytes());
    let out = s.run(DISASM, &["prog.bin", "-o", "missing/prog.lst"]);
    fails_with(&out, "cannot write 'missing/prog.lst'");
}

#[test]
fn a_failed_symbol_table_leaves_no_image() {
    let s = Scratch::new("symfail");
    s.file("prog.s", PROGRAM);
    let out = s.run(ASM, &["prog.s", "--sym", "missing/prog.sym"]);
    fails_with(&out, "cannot write symbol table");
    assert!(!s.exists("prog.bin"));
}

#[test]
fn local_labels_stay_out_of_the_symbol_file() {
    let s = Scratch::new("locals");
    s.file(
        "prog.s",
        ".org $c000\nstart:\n    ldx #>start\n@loop:\n    dex\n    bne @loop\n    rts\n",
    );
    ok(&s.run(ASM, &["prog.s", "--sym", "prog.sym"]));
    assert_eq!(s.read("prog.bin"), [0xA2, 0xC0, 0xCA, 0xD0, 0xFD, 0x60]);
    let sym = String::from_utf8(s.read("prog.sym")).unwrap();
    assert!(
        sym.contains("; start@loop         = $c002 (local)\n"),
        "{sym}"
    );
    // The file is still one the disassembler accepts.
    let out = s.run(
        DISASM,
        &["-a", "$c000", "--symbols", "prog.sym", "prog.bin"],
    );
    ok(&out);
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .starts_with("start:\n")
    );
}

#[test]
fn symbols_round_trip_between_the_tools() {
    let s = Scratch::new("symbols");
    s.file("prog.s", PROGRAM);
    ok(&s.run(ASM, &["prog.s", "--sym", "prog.sym"]));
    let sym = String::from_utf8(s.read("prog.sym")).unwrap();
    // An equate that is not an address is kept, as a comment.
    assert!(sym.contains("; BAUD"), "{sym}");
    assert!(sym.contains("start                = $c000"), "{sym}");

    let args = [
        "-a",
        "$c000",
        "--symbols",
        "prog.sym",
        "--source",
        "prog.bin",
    ];
    let out = s.run(DISASM, &args);
    ok(&out);
    let source = String::from_utf8(out.stdout).unwrap();
    assert!(
        source.contains("start:\n") && source.contains("bne loop\n"),
        "{source}"
    );
    s.file("again.s", &source);
    ok(&s.run(ASM, &["again.s"]));
    assert_eq!(s.read("again.bin"), IMAGE);

    // Names the assembler could not take back are rejected with their line.
    for (file, needle) in [
        ("$c000 a\n", "bad.sym:1: `a` is not a valid symbol name"),
        (
            "$c000 one\n$c002 one\n",
            "bad.sym:2: the name `one` is used twice",
        ),
        ("$c000 1st\n", "bad.sym:1: `1st` is not a valid symbol name"),
        ("\n$10000 far\n", "bad.sym:2: expected 'address name'"),
    ] {
        s.file("bad.sym", file);
        let out = s.run(DISASM, &["--symbols", "bad.sym", "prog.bin"]);
        fails_with(&out, needle);
    }

    // In a listing, a name that falls on no line still shows its address.
    s.file("off.sym", "$c004 inside\n$d000 far\n");
    s.file("img.bin", [0xD0, 0x02, 0xA9, 0xEA, 0xEA]);
    let out = s.run(DISASM, &["-a", "$c000", "--symbols", "off.sym", "img.bin"]);
    ok(&out);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "far = $d000\nc000:  bne inside\nc002:  lda #$ea\ninside:\nc004:  nop\n"
    );
}

#[test]
fn input_size_is_bounded() {
    let s = Scratch::new("bounds");
    fails_with(&s.run_with_stdin(DISASM, &["-"], b""), "empty input");
    let big = s.file("big.bin", vec![0xEA; 0x1_0001]);
    fails_with(&s.run(DISASM, &["big.bin"]), "larger than the limit");
    fs::write(&big, vec![0xEA; 0x1_0000]).unwrap();
    ok(&s.run(DISASM, &["big.bin"]));
    fails_with(&s.run(DISASM, &["-a", "1", "big.bin"]), "do not fit");
    fails_with(&s.run(DISASM, &["-a", "$10000", "big.bin"]), "16 bits");

    // An endless input is cut off at the limit instead of filling memory.
    if Path::new("/dev/zero").exists() {
        fails_with(&s.run(DISASM, &["/dev/zero"]), "larger than the limit");
        fails_with(
            &s.run(ASM, &["/dev/zero", "-o", "z.bin"]),
            "larger than the limit",
        );
        let args = ["--symbols", "/dev/zero", "big.bin"];
        fails_with(&s.run(DISASM, &args), "larger than the limit");
    }
}
