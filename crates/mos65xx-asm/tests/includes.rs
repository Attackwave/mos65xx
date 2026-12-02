//! `.include` and `.incbin` against real files.

use std::fs;
use std::path::PathBuf;

use mos65xx_asm::assembler::Assembler;
use mos65xx_asm::output::generate_binary;
use mos65xx_core::Cpu;

/// A scratch directory of its own for one test, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("mos65xx-inc-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// Assemble `main.s` with this content; the image or the diagnostics.
    fn assemble(&self, main: &str) -> Result<Vec<u8>, Vec<String>> {
        let name = self.file("main.s", main);
        let mut asm = Assembler::new(Cpu::M6502, 0);
        asm.source_root = Some(self.0.clone());
        asm.include_paths.push(self.0.join("lib"));
        match asm.assemble(&name, main) {
            Ok(()) => Ok(generate_binary(&asm.result.runs).unwrap()),
            Err(_) => Err(asm.diags.iter().map(|d| d.to_string()).collect()),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn search_order_and_nesting() {
    let s = Scratch::new("search");
    s.file("sub/inner.inc", "    .byte 2\n");
    // Found next to the including file, not next to the main file.
    s.file("sub/outer.inc", "    .byte 1\n.include \"inner.inc\"\n");
    s.file("lib/shared.inc", "    .byte 3\n");
    s.file("data.bin", [0xAA, 0xBB]);
    let image = s
        .assemble(".include \"sub/outer.inc\"\n.include \"shared.inc\"\n    .incbin \"data.bin\"\n")
        .unwrap();
    assert_eq!(image, [1, 2, 3, 0xAA, 0xBB]);

    let e = s.assemble(".include \"nowhere.inc\"\n").unwrap_err();
    assert!(
        e[0].contains("main.s:1: error: include file not found"),
        "{e:?}"
    );
    // An error inside an include names that file and its line.
    s.file("broken.inc", "    nop\n    .bogus\n");
    let e = s.assemble(".include \"broken.inc\"\n").unwrap_err();
    assert!(
        e[0].contains("broken.inc:2: error: unknown directive"),
        "{e:?}"
    );
}

#[test]
fn includes_are_read_when_reached() {
    let s = Scratch::new("lazy");
    // A branch not taken includes nothing, so the file need not exist.
    let image = s
        .assemble(".if 0\n.include \"missing.inc\"\n.endif\n    nop\n")
        .unwrap();
    assert_eq!(image, [0xEA]);

    // Include guards: each file is assembled once however often and
    // however circularly it is included.
    s.file(
        "a.inc",
        ".ifndef A_INC\nA_INC = 1\n.include \"b.inc\"\nAVAL = 1\n.endif\n",
    );
    s.file(
        "b.inc",
        ".ifndef B_INC\nB_INC = 1\n.include \"a.inc\"\nBVAL = 2\n.endif\n",
    );
    let main = ".include \"a.inc\"\n.include \"b.inc\"\n.include \"a.inc\"\n    lda #AVAL+BVAL\n";
    assert_eq!(s.assemble(main).unwrap(), [0xA9, 0x03]);

    // Without a guard, a cycle ends at the nesting limit.
    s.file("loop.inc", ".include \"loop.inc\"\n");
    let e = s.assemble(".include \"loop.inc\"\n").unwrap_err();
    assert!(e[0].contains("nested deeper than 16"), "{e:?}");

    // A macro and a repeat can include, and a label may precede it.
    s.file("one.inc", "    .byte 1\n");
    let main = ".macro inc f\n.include f\n.endmacro\n    inc \"one.inc\"\nhere: .include \"one.inc\"\n.rept 2\n.include \"one.inc\"\n.endr\n    .byte here\n";
    assert_eq!(s.assemble(main).unwrap(), [1, 1, 1, 1, 1]);
}

#[test]
fn blocks_do_not_cross_files() {
    let s = Scratch::new("blocks");
    s.file("open.inc", ".if 1\n    nop\n");
    let e = s.assemble(".include \"open.inc\"\n.endif\n").unwrap_err();
    assert!(
        e[0].contains("open.inc:1: error: `.if` without a matching .endif"),
        "{e:?}"
    );
    assert!(
        e[1].contains("main.s:2: error: `.endif` without a matching"),
        "{e:?}"
    );
}

#[test]
fn file_contents() {
    let s = Scratch::new("contents");
    // A byte-order mark is not part of the text.
    s.file("bom.inc", "\u{feff}first: .byte 7\n");
    assert_eq!(
        s.assemble(".include \"bom.inc\"\n    .byte first\n")
            .unwrap(),
        [7, 0]
    );
    s.file("latin1.inc", b"    nop\n    nop ; caf\xe9\n");
    let e = s.assemble(".include \"latin1.inc\"\n").unwrap_err();
    assert!(e[0].contains("line 2 is not valid UTF-8"), "{e:?}");

    // Only regular files are read: a directory is not one.
    fs::create_dir_all(s.0.join("dir")).unwrap();
    let e = s.assemble("    .incbin \"dir\"\n").unwrap_err();
    assert!(e[0].contains("not a readable regular file"), "{e:?}");
    let e = s.assemble(".include \"dir\"\n").unwrap_err();
    assert!(e[0].contains("not found as a regular file"), "{e:?}");
    let e = s.assemble("    .incbin \"missing.bin\"\n").unwrap_err();
    assert!(e[0].contains("main.s:1: error: .incbin"), "{e:?}");

    // An included binary has to fit the address space.
    s.file("fits.bin", vec![0x55; 0x1_0000]);
    assert_eq!(
        s.assemble("    .incbin \"fits.bin\"\n").unwrap().len(),
        0x1_0000
    );
    s.file("big.bin", vec![0x55; 0x1_0001]);
    let e = s.assemble("    .incbin \"big.bin\"\n").unwrap_err();
    assert!(e[0].contains("larger than the 64K address space"), "{e:?}");
}

#[test]
fn including_is_not_free() {
    let s = Scratch::new("budget");
    // Ten includes per level, eight levels deep, nothing in the leaves:
    // a hundred million file visits unless each one is charged.
    for level in 0..8 {
        let next = format!(".include \"f{}.inc\"\n", level + 1);
        s.file(&format!("f{level}.inc"), next.repeat(10));
    }
    s.file("f8.inc", "; nothing\n");
    let e = s.assemble(".include \"f0.inc\"\n    nop\n").unwrap_err();
    assert!(e[0].contains("expands to more than"), "{e:?}");

    // Comments and blank lines are text the run reads: a file of nothing
    // else is charged its size, and included under another spelling it is
    // still the same file, read once.
    s.file(
        "comments.inc",
        format!("; {}\n", "x".repeat(78)).repeat(70_000),
    );
    let spellings = |count: usize| -> String {
        (0..count)
            .map(|n| format!(".include \"{}comments.inc\"\n", "./".repeat(n)))
            .collect::<String>()
            + "    nop\n"
    };
    assert_eq!(s.assemble(&spellings(2)).unwrap(), [0xEA]);
    let e = s.assemble(&spellings(6)).unwrap_err();
    assert!(e[0].contains("expands to more than"), "{e:?}");
    let mut asm = Assembler::new(Cpu::M6502, 0);
    let main = s.file(
        "twice.s",
        ".include \"line.inc\"\n.include \"./line.inc\"\n nop\n",
    );
    s.file("line.inc", ".org 0\n");
    asm.assemble(&main, &fs::read_to_string(&main).unwrap())
        .unwrap();
    assert_eq!(
        asm.result.files_read.len(),
        1,
        "{:?}",
        asm.result.files_read
    );

    // A binary in a loop is read once, however often it is inserted and
    // however it is spelled.
    s.file("empty.bin", []);
    let mut asm = Assembler::new(Cpu::M6502, 0);
    asm.source_root = Some(s.0.clone());
    let src =
        ".rept 200000\n    .incbin \"empty.bin\"\n    .incbin \"./empty.bin\"\n.endr\n    nop\n";
    asm.assemble("loop.s", src).unwrap();
    assert_eq!(asm.result.files_read.len(), 1);

    // An include in a loop is charged every time, but read once.
    s.file("line.inc", ".org 0\n");
    let e = s
        .assemble(".rept 600000\n.include \"line.inc\"\n.endr\n")
        .unwrap_err();
    assert!(e[0].contains("expands to more than"), "{e:?}");
}

/// The same file reached through links in two directories finds its own
/// includes next to each, though it is read once.
#[cfg(unix)]
#[test]
fn a_linked_include_looks_next_to_its_link() {
    let s = Scratch::new("linked");
    s.file("lib/x.inc", ".include \"y.inc\"\n");
    s.file("a/y.inc", "    .byte 1\n");
    s.file("b/y.inc", "    .byte 2\n");
    for dir in ["a", "b"] {
        std::os::unix::fs::symlink(s.0.join("lib/x.inc"), s.0.join(dir).join("x.inc")).unwrap();
    }
    let image = s
        .assemble(".include \"a/x.inc\"\n.include \"b/x.inc\"\n")
        .unwrap();
    assert_eq!(image, [1, 2]);
}
