<div align="center">

<img src="assets/logo/logo.svg" width="112" alt="">

<h1>Cargo Speedup</h1>

Shortens rebuilds of Rust projects with many crates. When an edit cannot affect the other crates, they are not compiled again.

[Website](https://cargo-speedup.nafru.com/en/) | [Download](https://github.com/0furkancolak/cargo-speedup/releases/latest) | [Sponsor](https://github.com/sponsors/nafrucom)

English | [Türkçe](README.tr.md) | [Deutsch](README.de.md)

[![Release](https://img.shields.io/github/v/release/0furkancolak/cargo-speedup)](https://github.com/0furkancolak/cargo-speedup/releases/latest)
[![CI](https://github.com/0furkancolak/cargo-speedup/actions/workflows/ci.yml/badge.svg)](https://github.com/0furkancolak/cargo-speedup/actions/workflows/ci.yml)
[![Licence](https://img.shields.io/badge/Licence-Apache--2.0-blue)](LICENSE)

</div>

![cargo speedup build with --explain compiles the edited crate, builds the program and skips five crates, each with the reason](docs/ekran.png)

> [!IMPORTANT]
> This is a prototype. Use plain `cargo build` for releases and in CI.

## Why

You change one line inside a function. Cargo then recompiles every crate that depends on it, although most of them only see the signature of that function. In a workspace with many crates you wait for work that changes nothing.

Cargo Speedup compares the old and the new source. If no other crate can see the change, it compiles the edited crate, links the program and leaves the rest alone. It can also measure build settings on your own project and suggest the ones that help.

## Features

- **The same commands.** Type `cargo speedup` instead of `cargo` for `build`, `check`, `run` and `test`. Stable Rust is enough.
- **It says why.** `--explain` lists what was compiled, what was skipped and the reason for each.
- **Full builds when in doubt.** Everything it cannot judge counts as visible, and the dependent crates are compiled.
- **It measures settings.** `cargo speedup` tries debug information, linkers and more on a copy of your project.
- **No lucky numbers.** The best combination is measured a second time. If the gain does not repeat, nothing is suggested.
- **Your files stay as they are.** Settings are written only when you run `cargo speedup apply`.

## Results

rust-analyzer on Linux with 4 cores and Rust 1.101, `cargo build --bin rust-analyzer`, median of 3 runs:

| Edit | `cargo build` | `cargo speedup build` | Gain |
| --- | --- | --- | --- |
| `syntax`: a function body | 18.1 s | 3.1 s | 83% |
| `syntax`: a new private function | 17.2 s | 2.8 s | 84% |
| `base-db`: a function body | 15.7 s | 2.1 s | 87% |
| `hir-ty`, the largest crate: a function body | 12.9 s | 6.8 s | 48% |

**It does not help with every change.** Over 16 real commits in a row, the total went from 436 to 407 seconds, a gain of 7%, because most of them really change a shared interface. The difference shows in the small steps of edit, build and try. In a project with a single crate, expect nothing. The raw numbers are in [bench/results](bench/results).

## Install

You need Rust with `cargo`. After the installation, `cargo speedup` works in every project.

**macOS and Linux**, with [Homebrew](https://brew.sh):

```sh
brew install 0furkancolak/tap/cargo-speedup
```

**Windows**, with [Scoop](https://scoop.sh):

```powershell
scoop bucket add 0furkancolak https://github.com/0furkancolak/scoop-bucket
scoop install cargo-speedup
```

**Installers and archives** are on [the page of the latest release](https://github.com/0furkancolak/cargo-speedup/releases/latest):

| System | File |
| --- | --- |
| Windows (x86_64) | `-setup.exe`, installs for your user and adds the program to `PATH` |
| Debian and Ubuntu (x86_64) | `.deb` |
| Other Linux (x86_64) | `.tar.gz` |

The Mac package is signed and notarized by Apple. The Windows files are not signed, so Windows warns when you open a copy you downloaded by hand. You can check a download against the `SHA256SUMS` file on the same page.

**From source**, with Rust 1.89 or newer:

```sh
git clone https://github.com/0furkancolak/cargo-speedup
cd cargo-speedup
cargo install --locked --path .
```

## Quick start

```sh
cargo speedup build             # build, but skip crates that cannot see the change
cargo speedup build --explain   # also show what was skipped, and why
cargo speedup test              # the same for tests
cargo speedup                   # measure build settings, takes several minutes
cargo speedup apply             # write the measured settings to your project
```

To see it at work without a project of your own, run `./demo.sh` in a copy of this repository. It creates a small workspace, makes four builds with both commands and compares the programs.

## Limits

- **It is a prototype.** Use plain `cargo build` for releases and in CI.
- A macro call inside a function body can produce an `impl` that other crates see. If the call does not show it, the change can be missed. When something looks odd, compare with `cargo build`.
- In skipped crates, line numbers in panics and debug information of generic and inline code can stay old until the next full build.
- It works fully only for crates with `opt-level = 0`, and it does not touch dependencies outside the workspace.
- If a proc macro uses the edited crate, the crates that use the macro may be compiled again. On macOS and Windows this always happens.
- It cannot be combined with `RUSTC_WORKSPACE_WRAPPER`. If you alternate with plain `cargo build`, workspace crates are compiled twice.
- **The times above are from Linux.** On macOS and Windows only ripgrep was tried. The programs behaved the same and the gain was small. The Intel half of the Mac package was only started with Rosetta, never used on a real Intel Mac.

The [full list](docs/usage.md#limits-of-skipping) has the details, and measuring has [limits of its own](docs/usage.md#limits-of-measuring).

## Documentation

- [Usage](docs/usage.md): how it decides, all options and settings, how it measures, tests and benchmarks.
- [Changelog](CHANGELOG.md)
- [Security policy](SECURITY.md)

## Contributing

Bug reports and ideas are welcome as [issues](https://github.com/0furkancolak/cargo-speedup/issues). A build that differs from `cargo build` is the most useful report. Before you send a change, please run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked`. Security problems do not belong in a public issue. [SECURITY.md](SECURITY.md) describes how to report them privately.

## Support

Cargo Speedup is free. If it helps you, you can support the work through [GitHub Sponsors](https://github.com/sponsors/nafrucom), and every feature stays free either way.

## Licence

[Apache-2.0](LICENSE). The licences of the included libraries are in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).

Made by [Nafru](https://nafru.com). For anything else, use the [contact page](https://nafru.com/en/contact).
