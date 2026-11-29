# Contributing to mos65xx

Thank you for your interest in contributing to the MOS 65xx assembler and disassembler! We welcome bug reports, feature requests, documentation improvements, and code contributions.

Here are some guidelines to help you get started.

## How to Contribute

### 1. Reporting Bugs & Requesting Features
Before opening a new issue, please search the existing issues to see if it has already been reported or requested.

If you find a new bug or have a feature request:
1. Open an issue on GitHub.
2. Provide a clear description of the issue or feature.
3. For bugs, include a minimal reproducible example (e.g., the source line or the raw hex bytes of the instruction causing the issue, the CPU level, and the expected vs. actual output).

### 2. Development Setup

To set up a local development environment:

1. **Clone the repository**:
   ```bash
   git clone https://github.com/Attackwave/mos65xx.git
   cd mos65xx
   ```

2. **Install Rust** (via [rustup](https://rustup.rs/)) if you don't already have it.

3. **Build the workspace**:
   ```bash
   cargo build --all
   ```

### 3. Running Tests

Please ensure all tests, clippy, and formatting checks pass before submitting a Pull Request:

```bash
cargo test --all
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
```

A change to the opcode tables (`crates/mos65xx-core/src/opcodes.rs`), the encoder (`crates/mos65xx-asm/src/encoder.rs`) or the disassembler must keep the round-trip tests in `crates/mos65xx-disasm/tests/roundtrip.rs` passing: whatever the disassembler prints has to assemble back to the same bytes. A change to parsing needs a unit test next to the code it changes.

The files in `crates/mos65xx-asm/tests/goldens/` are reference data, most of it third-party; the `README.md` there says where each file comes from. Do not edit them to make a test pass.

### 4. Coding Guidelines

- **Docstrings**: Document all new public items with rustdoc comments in English.
- **English Comments**: Keep comments and variable names entirely in English.
- **`cargo fmt`/`cargo clippy`**: Code must be clean under `cargo fmt --all -- --check` and `cargo clippy --all-targets -- -D warnings`.
- **No panics on input**: Source text and binary images are untrusted. A malformed input is a diagnostic, never a panic, and never unbounded work.
- **Commit messages**: A short imperative title (`Fix the S-Record checksum`), then a body that says what changed and why.

### 5. Submitting a Pull Request (PR)

1. Fork the repository and create your branch from `main`.
   ```bash
   git checkout -b my-feature-branch
   ```
2. Commit your changes with clear, descriptive commit messages.
3. Push your branch to your fork.
4. Open a Pull Request against our `main` branch.
5. Describe what the change does and why.

### 6. Branch & Release Protections

- `main` is a protected branch: changes land via a Pull Request, and the PR's CI checks (build on three platforms, the MSRV check and the fuzz smoke run) must pass before merging. `cargo audit` runs as well and is reported, but a new advisory does not block a merge.
- Release tags (`v*`) are protected once pushed: they cannot be deleted or force-moved to a different commit.
- Publishing release binaries requires manual maintainer approval (a GitHub Environment gate) before the build runs.

### 7. Cutting a Release

1. Open a pull request titled `Release X.Y.Z` that sets `version` in the workspace `Cargo.toml` and updates both lock files (`cargo update --workspace`, and the same in `fuzz/`).
2. Squash-merge it with that title as the commit title. The release workflow reads the version from the title of the commit on `main` and checks it against `Cargo.toml`; any other title releases nothing.
3. Approve the `release` environment when the workflow asks. The build jobs test and build on every platform, the publish job creates the tag `vX.Y.Z`, the release, `SHA256SUMS` and the build attestations.

Pushing a tag `vX.Y.Z` by hand works as well, for a commit that is on `main`.
