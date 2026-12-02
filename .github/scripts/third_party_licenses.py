"""Write the licence texts of the third-party crates the command-line
tools are built from for one target, for shipping next to the binaries.

Usage: third_party_licenses.py TARGET OUTPUT

Reads `cargo metadata` for the locked dependency graph, follows the normal
(non-dev, non-build) dependencies of the `mos65xx-cli` package, and copies
every LICENSE, COPYING or NOTICE file each crate ships. A crate without any
such file fails the run: its terms would be missing from the release.

Next to OUTPUT it puts RUST-LIBRARY-COPYRIGHT.html, the notices of the Rust
standard library compiled into every binary, as the toolchain ships them.
For a musl target it appends the notice of the musl C library, which the
toolchain links in statically; the run fails if the bundled musl is not
the version the stored notice belongs to.
"""

import json
import pathlib
import shutil
import subprocess
import sys


MUSL_VERSION = "1.2.5"
MUSL_NOTICE = pathlib.Path(__file__).parent.parent / "licenses" / f"musl-{MUSL_VERSION}-COPYRIGHT"


def musl_notice(sysroot: str, target: str) -> str:
    """The musl notice for a musl target, empty for any other."""
    if not target.endswith("-musl"):
        return ""
    libc = pathlib.Path(sysroot, "lib", "rustlib", target, "lib", "self-contained", "libc.a")
    # Simplification: musl keeps its version as a bare NUL-terminated string
    # in libc.a; probing for it beats parsing the archive.
    if f"\0{MUSL_VERSION}\0".encode() not in libc.read_bytes():
        sys.exit(f"{libc} is not musl {MUSL_VERSION}: update {MUSL_NOTICE.name}")
    text = MUSL_NOTICE.read_text(encoding="utf-8").rstrip()
    return f"{'=' * 72}\nmusl {MUSL_VERSION} (MIT), the C library linked in statically\n{'=' * 72}\n\n{text}\n"


def main() -> None:
    target, output = sys.argv[1], pathlib.Path(sys.argv[2])
    meta = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    workspace = set(meta["workspace_members"])
    root = next(i for i in workspace if packages[i]["name"] == "mos65xx-cli")

    linked, todo = set(), [root]
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            normal = any(kind["kind"] is None for kind in dep["dep_kinds"])
            if normal and dep["pkg"] not in linked:
                linked.add(dep["pkg"])
                todo.append(dep["pkg"])

    parts = []
    for pkg in sorted((packages[i] for i in linked - workspace), key=lambda p: p["name"]):
        directory = pathlib.Path(pkg["manifest_path"]).parent
        files = sorted(
            f for f in directory.iterdir()
            if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE"))
        )
        if not files:
            sys.exit(f"{pkg['name']} {pkg['version']} ships no licence file")
        parts.append(f"{'=' * 72}\n{pkg['name']} {pkg['version']} ({pkg.get('license') or 'see below'})\n{'=' * 72}\n")
        for f in files:
            parts.append(f"--- {f.name}\n\n{f.read_text(encoding='utf-8', errors='replace').rstrip()}\n\n")
    sysroot = subprocess.run(
        ["rustc", "--print", "sysroot"], check=True, capture_output=True, text=True
    ).stdout.strip()
    output.write_text(
        "The binaries in this archive are built from the following third-party crates,\n"
        "and from the Rust standard library, whose terms are in RUST-LIBRARY-COPYRIGHT.html.\n\n"
        + "".join(parts)
        + musl_notice(sysroot, target),
        encoding="utf-8",
    )
    library = pathlib.Path(sysroot, "share", "doc", "rust", "COPYRIGHT-library.html")
    if not library.is_file():
        sys.exit(f"the toolchain ships no {library}")
    shutil.copyfile(library, output.with_name("RUST-LIBRARY-COPYRIGHT.html"))


if __name__ == "__main__":
    main()
