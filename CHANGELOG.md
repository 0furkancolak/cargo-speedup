# Changelog

## 0.2.0

The first public release. It is still a prototype.

- Packages for macOS (Apple Silicon and Intel), Linux and Windows, a setup program for Windows and a `.deb` package for Debian and Ubuntu
- Installation with Homebrew and Scoop
- The licence is Apache-2.0 instead of MIT or Apache-2.0
- README in English, Turkish and German
- `demo.sh` and the benchmark scripts also work when `CARGO_TARGET_DIR` is set

## 0.1.0 (not released)

- `cargo speedup build`, `check`, `run` and `test` skip crates that an edit cannot affect. `--explain` shows the reasons.
- `cargo speedup` measures build settings on a copy of the project, and `cargo speedup apply` writes the result.
- Works on Linux, macOS and Windows.
