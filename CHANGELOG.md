# Changelog

## Unreleased

- `--remote <host>`, or `CARGO_SPEEDUP_REMOTE`, compiles on another Linux or macOS machine over SSH, for `build`, `check`, `run` and `test`. This machine links and runs the programs.
- `--link here` and `--link there` choose the machine that links, and `--run-there` runs programs and tests on the other machine.
- C code for a Mac is compiled with Zig when the other machine runs Linux.

## 0.2.0

The first public release.

- Packages for macOS (Apple Silicon and Intel), Linux and Windows, a setup program for Windows and a `.deb` package for Debian and Ubuntu
- Installation with Homebrew and Scoop
- The licence is Apache-2.0 instead of MIT or Apache-2.0
- README in English, Turkish and German
- `demo.sh` and the benchmark scripts also work when `CARGO_TARGET_DIR` is set

## 0.1.0 (not released)

- `cargo speedup build`, `check`, `run` and `test` skip crates that an edit cannot affect. `--explain` shows the reasons.
- `cargo speedup` measures build settings on a copy of the project, and `cargo speedup apply` writes the result.
- Works on Linux, macOS and Windows.
