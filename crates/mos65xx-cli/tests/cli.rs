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
    let out = s.run(ASM, &["warn.s", "--origin", "$10001"]);
    fails_with(&out, "the 6502 has no address $010001");
    fails_with(&s.run(ASM, &["warn.s", "--origin", "$1000000"]), "24 bits");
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

    // A replaced file keeps its permissions; a symbolic link keeps
    // pointing at its file, which is the one replaced; a file with a
    // second name is written in place, so both names see the output.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let mode = |name: &str| fs::metadata(s.0.join(name)).unwrap().permissions().mode() & 0o777;
        s.file("private.lst", "old");
        fs::set_permissions(s.0.join("private.lst"), fs::Permissions::from_mode(0o600)).unwrap();
        ok(&s.run(DISASM, &["-a", "$c000", "prog.bin", "-o", "private.lst"]));
        assert_eq!(
            (s.read("private.lst"), mode("private.lst")),
            (listing.into(), 0o600)
        );
        s.file("real.lst", "old");
        symlink("real.lst", s.0.join("link.lst")).unwrap();
        ok(&s.run(DISASM, &["-a", "$c000", "prog.bin", "-o", "link.lst"]));
        let link = fs::symlink_metadata(s.0.join("link.lst")).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!(s.read("real.lst"), listing.as_bytes());
        s.file("one.lst", "old");
        fs::hard_link(s.0.join("one.lst"), s.0.join("two.lst")).unwrap();
        ok(&s.run(DISASM, &["-a", "$c000", "prog.bin", "-o", "one.lst"]));
        assert_eq!(s.read("two.lst"), listing.as_bytes());
    }
}

#[test]
fn a_failed_symbol_table_leaves_no_image() {
    let s = Scratch::new("symfail");
    s.file("prog.s", PROGRAM);
    let out = s.run(ASM, &["prog.s", "--sym", "missing/prog.sym"]);
    fails_with(&out, "symbol table: cannot write");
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
fn the_wide_level_end_to_end() {
    let s = Scratch::new("wide");
    let program = "\
        .org $018000
RAM = $7e0000
start:  rep #$30
        .a16
        .i16
        lda #$1234
@loop:  dex
        bne @loop
        sta RAM
        jml start
";
    s.file("prog.s", program);
    let image = [
        0xC2, 0x30, 0xA9, 0x34, 0x12, 0xCA, 0xD0, 0xFD, 0x8F, 0x00, 0x00, 0x7E, 0x5C, 0x00, 0x80,
        0x01,
    ];
    ok(&s.run(ASM, &["-c", "65816", "prog.s", "--sym", "prog.sym"]));
    assert_eq!(s.read("prog.bin"), image);
    // Addresses carry their bank in the symbol file, and the 65816 takes
    // them back.
    let sym = String::from_utf8(s.read("prog.sym")).unwrap();
    assert!(sym.contains("start                = $018000\n"), "{sym}");
    assert!(sym.contains("RAM                  = $7e0000\n"), "{sym}");
    assert!(
        sym.contains("; start@loop         = $018005 (local)\n"),
        "{sym}"
    );
    let base = ["-c", "65816", "-a", "$018000", "--symbols", "prog.sym"];
    let out = s.run(DISASM, &[&base[..], &["prog.bin"]].concat());
    ok(&out);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "\
RAM = $7e0000
start:
018000:  rep #$30
018002:  lda #$1234
L018005:
018005:  dex
018006:  bne L018005
018008:  sta $7e0000
01800c:  jml $018000
"
    );
    ok(&s.run(
        DISASM,
        &[&base[..], &["--source", "prog.bin", "-o", "again.s"]].concat(),
    ));
    let source = String::from_utf8(s.read("again.s")).unwrap();
    assert!(
        source.contains("        .a16\n        .i16\n        lda #$1234\n"),
        "{source}"
    );
    ok(&s.run(ASM, &["-c", "65816", "again.s"]));
    assert_eq!(s.read("again.bin"), image);

    // The record formats carry the bank.
    ok(&s.run(ASM, &["-c", "65816", "prog.s", "-f", "srecord"]));
    let srec = String::from_utf8(s.read("prog.srec")).unwrap();
    assert!(
        srec.contains("\nS214018000C230A93412CAD0FD8F00007E5C008001"),
        "{srec}"
    );
    assert!(srec.ends_with("\nS8040180007A\n"), "{srec}");
    ok(&s.run(ASM, &["-c", "65816", "prog.s", "-f", "intel-hex"]));
    let hex = String::from_utf8(s.read("prog.hex")).unwrap();
    assert!(
        hex.starts_with(":020000040001F9\n:10800000C230A93412CAD0FD8F00007E5C008001"),
        "{hex}"
    );

    // The level comes from the command line or from the source; the
    // other levels have neither the bank nor the instructions.
    fails_with(&s.run(ASM, &["prog.s"]), "out of range");
    let out = s.run(DISASM, &["-a", "$018000", "prog.bin"]);
    fails_with(&out, "the 6502 has no address $018000");
    let out = s.run(DISASM, &["--symbols", "prog.sym", "prog.bin"]);
    fails_with(&out, "prog.sym:3: the 6502 has no address $7e0000");
    s.file("origin.s", "    lda #1\n");
    ok(&s.run(
        ASM,
        &[
            "-c", "w65c816", "--origin", "$ff8000", "origin.s", "-f", "srecord",
        ],
    ));
    let srec = String::from_utf8(s.read("origin.srec")).unwrap();
    assert!(srec.contains("\nS206FF8000A901D0\n"), "{srec}");
    // An origin with a bank byte is for the level the source selects.
    s.file("level.s", ".setcpu \"65816\"\n    xba\n");
    ok(&s.run(ASM, &["--origin", "$018000", "level.s", "-f", "intel-hex"]));
    assert!(
        s.read("level.hex")
            .starts_with(b":020000040001F9\n:01800000EB94\n")
    );
    let out = s.run(ASM, &["--origin", "$018000", "origin.s"]);
    fails_with(&out, "the 6502 has no address $018000");
    // A name the disassembler would have to repeat without bound.
    s.file("long.sym", format!("$018000 {}\n", "n".repeat(129)));
    let args = [
        "-c",
        "65816",
        "-a",
        "$018000",
        "--symbols",
        "long.sym",
        "prog.bin",
    ];
    fails_with(
        &s.run(DISASM, &args),
        "long.sym:1: a name of 129 characters is longer than the 128",
    );
}

#[test]
fn tracing_end_to_end() {
    let s = Scratch::new("trace");
    // RESET: JSR sub; JMP done; a text no path reaches; sub: LDX #$1234
    // with 16-bit index registers; done: RTS. Then the vectors.
    let mut image = vec![0u8; 0x100];
    image[..14].copy_from_slice(&[
        0x20, 0x0B, 0xFF, 0x4C, 0x0E, 0xFF, b'h', b'e', b'l', b'l', b'o', 0xA2, 0x34, 0x12,
    ]);
    image[14] = 0x60;
    image[0xFC..].copy_from_slice(&[0x00, 0xFF, 0x00, 0x00]);
    s.file("rom.bin", &image);
    let base = [
        "-c",
        "65816",
        "-a",
        "$ff00",
        "--entry",
        "$ff0b:i16",
        "--trace",
    ];
    let out = s.run(
        DISASM,
        &[&base[..], &["--source", "-o", "rom.s", "rom.bin"]].concat(),
    );
    ok(&out);
    let src = String::from_utf8(s.read("rom.s")).unwrap();
    assert!(src.contains("Lff00:\n        jsr $ff0b\n        jmp $ff0e\n        .byte $68,$65,$6c,$6c,$6f\n        .i16\nLff0b:\n        ldx #$1234\n"), "{src}");
    ok(&s.run(ASM, &["-c", "65816", "rom.s", "-o", "again.bin"]));
    assert_eq!(s.read("again.bin"), image);
    // The call from the reset vector meets the entry with other widths,
    // and both paths run into the byte marked as data: one warning each.
    let out = s.run(
        DISASM,
        &[
            "-c",
            "65816",
            "-a",
            "$ff00",
            "--entry",
            "$ff0b:i16",
            "--data",
            "$ff0e-$ff0e",
            "rom.bin",
        ],
    );
    ok(&out);
    assert_eq!(
        stderr(&out),
        "warning: $ff0b: reached with .a8/.i8 but decoded with .a8/.i16\n\
         warning: $ff0e: reaches bytes marked as data\n"
    );
    fails_with(
        &s.run(DISASM, &["-c", "6502", "--entry", "0:a16", "rom.bin"]),
        "no register widths",
    );
    fails_with(
        &s.run(DISASM, &["--entry", "$100", "rom.bin"]),
        "outside the image",
    );
    fails_with(
        &s.run(DISASM, &["--data", "5", "rom.bin"]),
        "expected START-END",
    );
    fails_with(
        &s.run(DISASM, &["-a", "$1000", "--trace", "rom.bin"]),
        "no interrupt vector",
    );
}

#[test]
fn tables_lead_to_code() {
    let s = Scratch::new("pointers");
    // A table at $1000 to the RTS at $1004 and to $2000, then an RTS that
    // only the table reaches and a NOP that nothing reaches.
    s.file("t.bin", [0x04, 0x10, 0x00, 0x20, 0x60, 0xEA]);
    let out = s.run(DISASM, &["-a", "$1000", "--table", "$1000-$1003", "t.bin"]);
    ok(&out);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "1000:  .byte $04,$10,$00,$20\nL1004:\n1004:  rts\n1005:  .byte $ea\n"
    );
    let out = s.run(DISASM, &["-a", "$1000", "--table", "$1002-$1003", "t.bin"]);
    fails_with(&out, "no interrupt vector");
    assert!(stderr(&out).contains("warning: --table $1002-$1003: no pointer leads into the image"));
    fails_with(
        &s.run(DISASM, &["--table", "0-1:a16", "t.bin"]),
        "no register widths",
    );
    fails_with(
        &s.run(DISASM, &["--table", "0-1:wide", "t.bin"]),
        "unknown option 'wide'",
    );
    fails_with(
        &s.run(DISASM, &["--entry", "0:long", "t.bin"]),
        "unknown option 'long'",
    );
}

#[test]
fn auto_follows_the_tables_it_finds() {
    let s = Scratch::new("auto");
    // JMP ($8003,X) through a table to RTS and NOP; RTS.
    s.file(
        "j.bin",
        [0x7C, 0x03, 0x80, 0x07, 0x80, 0x08, 0x80, 0x60, 0xEA, 0x60],
    );
    let args = ["-c", "65c02", "-a", "$8000", "--entry", "$8000", "j.bin"];
    let out = s.run(DISASM, &[&["--auto"][..], &args].concat());
    ok(&out);
    assert!(stderr(&out).contains("note: --table $8003-$8006 (from $8000)\n"));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("8003:  .byte $07,$80,$08,$80\nL8007:\n8007:  rts\n"),
        "{text}"
    );
    // Without --auto the table stays unknown.
    let out = s.run(DISASM, &args);
    ok(&out);
    assert!(!stderr(&out).contains("note:"));
    // The note names the widths its targets were traced with, so that
    // giving it as an option decodes them the same: REP #$30 first.
    let mut wide = vec![0xC2, 0x30, 0x7C, 0x05, 0x80, 0x07, 0x80];
    wide.extend([0xA9, 0x34, 0x12, 0x60]);
    s.file("w.bin", wide);
    let args = ["-c", "65816", "-a", "$8000", "--entry", "$8000", "w.bin"];
    let out = s.run(DISASM, &[&["--auto"][..], &args].concat());
    assert!(stderr(&out).contains("note: --table $8005-$8006:a16:i16 (from $8002)\n"));
    let pinned = s.run(
        DISASM,
        &[&args[..], &["--table", "$8005-$8006:a16:i16"]].concat(),
    );
    assert_eq!(pinned.stdout, out.stdout);
    // A given dispatcher: its calls are followed by a table.
    s.file("d.bin", [0x20, 0x06, 0x80, 0x07, 0x80, 0x60, 0x60, 0x60]);
    let args = [
        "-a",
        "$8000",
        "--entry",
        "$8000",
        "--dispatch",
        "$8006",
        "d.bin",
    ];
    let out = s.run(DISASM, &args);
    ok(&out);
    assert!(stderr(&out).contains("note: --table $8003-$8004 (from $8000)\n"));
    fails_with(
        &s.run(DISASM, &["--dispatch", "$8006:wide", "d.bin"]),
        "unknown option 'wide' (known: long)",
    );
}

#[test]
fn a_rom_is_traced_across_its_banks() {
    let s = Scratch::new("rom");
    // A copier header, then a LoROM of two pieces: reset at $00:8000
    // calls $01:8000 through its mirror.
    let mut rom = vec![0u8; 512 + 0x10000];
    rom[512..518].copy_from_slice(&[0x22, 0x00, 0x80, 0x81, 0x80, 0xFE]);
    rom[512 + 0x7FFC..512 + 0x7FFE].copy_from_slice(&[0x00, 0x80]);
    rom[512 + 0x8000] = 0x6B;
    s.file("game.smc", &rom);
    let out = s.run(
        DISASM,
        &[
            "--map", "lorom", "--trace", "--source", "-o", "src", "game.smc",
        ],
    );
    ok(&out);
    for (bank, piece) in ["00", "01"].iter().zip(rom[512..].chunks(0x8000)) {
        let name = format!("src/bank_{bank}.s");
        ok(&s.run(ASM, &["-c", "65816", &name, "-o", "piece.bin"]));
        assert_eq!(s.read("piece.bin"), piece, "{bank}");
    }
    let bank1 = String::from_utf8(s.read("src/bank_01.s")).unwrap();
    assert!(
        bank1.starts_with(".org $018000\nL018000:\n        rtl\n"),
        "{bank1}"
    );
    // The listing runs through both pieces.
    let out = s.run(
        DISASM,
        &["--map", "LoROM", "--entry", "$808000", "game.smc"],
    );
    ok(&out);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("L8000:\n8000:  jsl $818000\n"), "{text}");
    assert!(text.contains("L018000:\n018000:  rtl\n"), "{text}");
    fails_with(
        &s.run(DISASM, &["--map", "lorom", "--source", "game.smc"]),
        "give -o DIRECTORY",
    );
    fails_with(
        &s.run(DISASM, &["--map", "exhirom", "game.smc"]),
        "unknown mapping",
    );
    // Neither place has a header or a reset vector into the ROM area.
    s.file("blank.smc", vec![0u8; 0x10000]);
    fails_with(
        &s.run(DISASM, &["--map", "auto", "blank.smc"]),
        "give --map lorom or --map hirom",
    );
    // No header, but only the LoROM place has a reset vector: that alone
    // does not tell.
    fails_with(
        &s.run(DISASM, &["--map", "auto", "--trace", "game.smc"]),
        "give --map lorom or --map hirom",
    );
    // With a LoROM header after the copier header: map mode $20, a
    // 64K size, a title, and the checksum pair.
    let mut named = rom.clone();
    let h = 512 + 0x7FC0;
    named[h..h + 0x15].copy_from_slice(b"TWO BANKS            ");
    named[h + 0x15] = 0x20;
    named[h + 0x17] = 6;
    named[h + 0x1C..h + 0x20].copy_from_slice(&[0x00, 0x00, 0xFF, 0xFF]);
    s.file("named.smc", &named);
    let out = s.run(DISASM, &["--map", "auto", "--trace", "named.smc"]);
    ok(&out);
    assert!(stderr(&out).contains("note: --map auto: lorom"));
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("018000:  rtl\n")
    );
    fails_with(
        &s.run(DISASM, &["--map", "hirom", "-c", "6502", "game.smc"]),
        "for the 65816",
    );
    // Clap refuses the combination with its own exit code.
    let out = s.run(DISASM, &["--map", "lorom", "-a", "$8000", "game.smc"]);
    assert!(!out.status.success() && stderr(&out).contains("cannot be used with"));
    fails_with(
        &s.run(
            DISASM,
            &["--map", "lorom", "--source", "-o", "src", "src/bank_00.s"],
        ),
        "would overwrite",
    );
}

#[test]
fn an_nes_rom_is_traced_bank_by_bank() {
    let s = Scratch::new("nes");
    // UxROM (mapper 2) of three 16K banks, with an old dumper's signature
    // in the header and some CHR. Bank 0 at $8000: JSR $C003; RTS. The
    // fixed bank: JMP $8000; RTS; reset at $C000.
    let mut file = b"NES\x1A\x03\x01\x20DiskDude!".to_vec();
    let mut prg = vec![0u8; 0xC000];
    prg[..4].copy_from_slice(&[0x20, 0x03, 0xC0, 0x60]);
    prg[0x8000..0x8004].copy_from_slice(&[0x4C, 0x00, 0x80, 0x60]);
    prg[0xBFFC..0xBFFE].copy_from_slice(&[0x00, 0xC0]);
    file.extend_from_slice(&prg);
    file.extend_from_slice(&[0xAA; 0x2000]);
    s.file("game.nes", &file);
    let out = s.run(
        DISASM,
        &[
            "--map", "auto", "--trace", "--source", "-o", "src", "game.nes",
        ],
    );
    ok(&out);
    let err = stderr(&out);
    assert!(err.contains("note: --map auto: nes"), "{err}");
    assert!(
        err.contains("note: iNES mapper 2, 48K PRG; bytes 7-15"),
        "{err}"
    );
    for (bank, piece) in ["00", "01", "02"].iter().zip(prg.chunks(0x4000)) {
        let name = format!("src/bank_{bank}.s");
        ok(&s.run(ASM, &[&name, "-o", "piece.bin"]));
        assert_eq!(s.read("piece.bin"), piece, "{bank}");
    }
    // Which bank the jump goes to is not known, so nothing reaches the
    // RTS but the call of bank 0.
    let fixed = String::from_utf8(s.read("src/bank_02.s")).unwrap();
    assert!(
        fixed.starts_with(".org $c000\nLc000:\n        jmp $8000\n        .byte $60,"),
        "{fixed}"
    );
    // The listing carries the bank; an entry with one traces bank 0.
    let out = s.run(DISASM, &["--map", "nes", "--entry", "$008000", "game.nes"]);
    ok(&out);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("L8000:\n8000:  jsr $c003\n"), "{text}");
    assert!(text.contains("Lc000:\n02c000:  jmp $8000\n"), "{text}");
    // A name stands for one address across the banks; one that falls on
    // no line is defined in the listing.
    s.file("dup.sym", "$008000 here\n$02c000 here\n");
    fails_with(
        &s.run(
            DISASM,
            &["--map", "nes", "--symbols", "dup.sym", "game.nes"],
        ),
        "the name `here` is used twice",
    );
    s.file("mid.sym", "$02c001 mid\n");
    let args = [
        "--map",
        "nes",
        "--trace",
        "--symbols",
        "mid.sym",
        "game.nes",
    ];
    let out = s.run(DISASM, &args);
    ok(&out);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("mid = $02c001\n"), "{text}");
    // Banks of another ROM in the directory are not mixed in.
    s.file("src/bank_07.s", "");
    fails_with(
        &s.run(
            DISASM,
            &["--map", "nes", "--source", "-o", "src", "game.nes"],
        ),
        "holds bank_07.s",
    );
    fails_with(
        &s.run(DISASM, &["--map", "nes", "-c", "65816", "game.nes"]),
        "runs a 6502",
    );
    file[6] = 0x50;
    s.file("odd.nes", &file);
    fails_with(
        &s.run(DISASM, &["--map", "nes", "odd.nes"]),
        "iNES mapper 5 is not supported",
    );
    fails_with(
        &s.run(DISASM, &["--map", "nes", "piece.bin"]),
        "not an iNES file",
    );
}

#[test]
fn no_run_replaces_a_file_it_reads() {
    let s = Scratch::new("reads");
    s.file("defs.inc", "V = 7\n");
    s.file("data.bin", [1, 2]);
    s.file(
        "prog.s",
        ".include \"defs.inc\"\n    lda #V\n    .incbin \"data.bin\"\n",
    );
    // The CLI wires the include path and the directory of the source.
    fs::create_dir_all(s.0.join("lib")).unwrap();
    s.file("lib/more.inc", "W = 9\n");
    s.file("deep.s", ".include \"more.inc\"\n    .byte W\n");
    ok(&s.run(ASM, &["deep.s", "-I", "lib"]));
    assert_eq!(s.read("deep.bin"), [9]);
    for args in [
        vec!["prog.s", "-o", "defs.inc"],
        vec!["prog.s", "-o", "data.bin"],
        vec!["prog.s", "-o", "out.bin", "--sym", "./defs.inc"],
    ] {
        fails_with(&s.run(ASM, &args), "which the source reads");
    }
    assert_eq!(s.read("defs.inc"), b"V = 7\n");
    assert_eq!(s.read("data.bin"), [1, 2]);
    ok(&s.run(ASM, &["prog.s"]));
    assert_eq!(s.read("prog.bin"), [0xA9, 7, 1, 2]);
    // Switched off, the source reads nothing.
    let out = s.run(ASM, &["prog.s", "--no-file-access", "-o", "x.bin"]);
    fails_with(&out, "file access is disabled");

    // A file redirected into stdin is an input too.
    #[cfg(unix)]
    {
        let redirect = |tool: &str, args: &[&str], file: &str| {
            let input = fs::File::open(s.0.join(file)).unwrap();
            Command::new(tool)
                .args(args)
                .current_dir(&s.0)
                .stdin(input)
                .output()
                .unwrap()
        };
        let out = redirect(ASM, &["-", "-o", "prog.s"], "prog.s");
        fails_with(&out, "would overwrite the source");
        s.file("img.bin", IMAGE);
        let out = redirect(DISASM, &["-", "-o", "img.bin"], "img.bin");
        fails_with(&out, "would overwrite the input '<stdin>'");
        assert_eq!(s.read("img.bin"), IMAGE);
    }
    let out = s.run(DISASM, &["-", "--symbols", "-"]);
    fails_with(&out, "one input only");
}

#[test]
fn a_failed_disassembly_creates_no_output() {
    let s = Scratch::new("atomic");
    s.file("img.bin", IMAGE);
    s.file("bad.sym", "$c000 start\nnonsense\n");
    let args = [
        "-a",
        "$c000",
        "--symbols",
        "bad.sym",
        "img.bin",
        "-o",
        "new.lst",
    ];
    fails_with(&s.run(DISASM, &args), "bad.sym:2");
    assert!(!s.exists("new.lst"));
    // Written in one piece; no temporary file stays behind.
    ok(&s.run(DISASM, &["-a", "$c000", "img.bin", "-o", "new.lst"]));
    let names: Vec<_> = fs::read_dir(&s.0)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 3, "{names:?}");
}

#[test]
fn diagnostics_quote_input_safely() {
    let s = Scratch::new("quote");
    s.file("evil.s", " \u{1b}[31mEVIL\u{1b}[0m\n");
    let out = s.run(ASM, &["evil.s"]);
    assert!(!stderr(&out).contains('\u{1b}'), "{}", stderr(&out));
    assert!(stderr(&out).contains("\\u{1b}[31mevil"), "{}", stderr(&out));
    // A long line in a symbol file is quoted in part.
    s.file("img.bin", IMAGE);
    s.file("long.sym", "x".repeat(100_000));
    let out = s.run(DISASM, &["--symbols", "long.sym", "img.bin"]);
    fails_with(&out, "long.sym:1:");
    assert!(stderr(&out).len() < 1000, "{}", stderr(&out).len());
}

#[test]
fn every_symbol_table_is_a_symbol_file() {
    let s = Scratch::new("table");
    let long = "n".repeat(129);
    s.file("prog.s", format!(".org $c000\n{long}:\nstart: nop\n"));
    ok(&s.run(ASM, &["prog.s", "--sym", "prog.sym"]));
    let sym = String::from_utf8(s.read("prog.sym")).unwrap();
    assert!(sym.contains("(name too long for --symbols)"), "{sym}");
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
    // More names than the disassembler takes are counted, not listed.
    let many: String = (0..70_000).map(|i| format!("e{i} = {i}\n")).collect();
    s.file("many.s", many + "    nop\n");
    ok(&s.run(ASM, &["many.s", "--sym", "many.sym"]));
    let sym = String::from_utf8(s.read("many.sym")).unwrap();
    assert!(
        sym.ends_with("; 4464 more symbols are not listed\n"),
        "{}",
        &sym[sym.len() - 80..]
    );
    ok(&s.run(DISASM, &["--symbols", "many.sym", "many.bin"]));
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
        (
            "\n$10000 far\n",
            "bad.sym:2: the 6502 has no address $010000",
        ),
        ("\n$1000000 far\n", "bad.sym:2: expected 'address name'"),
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
    let out = s.run(DISASM, &["-a", "$10000", "big.bin"]);
    fails_with(&out, "the 6502 has no address $010000");
    fails_with(&s.run(DISASM, &["-a", "$1000000", "big.bin"]), "24 bits");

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
