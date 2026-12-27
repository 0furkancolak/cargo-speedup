# Cargo Speedup reference

A short introduction and the installation are on the [README](../README.md) page.

## Skipping needless builds

Type `cargo speedup` instead of `cargo`:

```bash
cargo speedup build
```

`check`, `run` and `test` work the same way. Stable Rust is enough.

Add `--explain` to see what was compiled, what was skipped, and why:

```text
$ cargo speedup build --explain
  compiled core_lib                   0.1s  no other crate can see the change
  built    app                        0.1s  contains code of its dependencies
  skipped  parser                           nothing it uses changed
  skipped  search                           nothing it uses changed
```

### Live demonstration

```bash
./demo.sh
```

It creates a small workspace, makes four different edits and builds each of them with both `cargo build` and `cargo speedup build`. It shows the times, the reasons for the decisions, and that both programs print the same. It takes about a minute.

### Results

rust-analyzer, Linux with 4 cores, Rust 1.101, `cargo build --bin rust-analyzer`. Median of 3 runs:

| Edit | `cargo build` | `cargo speedup build` | Gain |
|---|---|---|---|
| `syntax`: function body | 18.1 s | 3.1 s | 83% |
| `syntax`: new private function | 17.2 s | 2.8 s | 84% |
| `syntax`: new private `struct`, `use`, `const` and function | 23.0 s | 3.0 s | 87% |
| `base-db`: function body | 15.7 s | 2.1 s | 87% |
| `hir-ty` (the largest crate): function body | 12.9 s | 6.8 s | 48% |

**It does not help with every change.** When 16 real commits in a row were built as a whole, the total was 407 s instead of 436 s (7%), because most of them really change a shared interface. The best commit took 7.3 s instead of 16.9 s. For commits without a crate to skip, the difference between the two is measurement noise, about ±10%. The real gain is in small steps of edit, build and try. Expect nothing in projects with a single crate.

Correctness: in all builds above, and in 40 commits of ripgrep, both programs printed the same for the commands that were tried. ripgrep's own tests also passed when built with the tool. [Tests](#tests) describes how to repeat this.

### How it works

When a crate changes, Cargo recompiles every crate that depends on it. But those crates see only the signature of most functions.

```mermaid
flowchart TD
    A[Cargo calls rustc for a crate] --> B{Did its source or the<br>metadata it uses change?}
    B -- No --> C[Skip: use the previous output]
    B -- "Only its source" --> D{Can other crates<br>see the change?}
    D -- No --> E[Compile, but keep the old metadata]
    E --> C2[Crates above see no change and are skipped]
    D -- Yes --> F[Compile normally]
    B -- "Metadata it uses" --> F
    C2 --> G[The program is always linked again]
    F --> G
```

To answer whether other crates can see a change, the tool parses the old and the new source and compares them:

- **Invisible:** bodies of ordinary functions, tests, doc comments, and private functions, types, constants and `use` lines that cannot be reached from outside.
- **Visible:** signatures, `pub` items, generic, `const`, `async` and `#[inline]` functions, `-> impl Trait`, default methods of traits, macros, and unknown attributes. Private items that any of these mention count as visible too. So does everything that is uncertain.

### Limits of skipping

- It is a prototype. Use plain `cargo build` for releases and in CI.
- In skipped crates, debug information and panic line numbers of generic and inline code can stay old until the next full build.
- Rarely, an instance of generic code that a dependent crate uses disappears. The linker notices, and the tool makes a full build by itself, which takes longer than usual.
- If a macro call in a body produces an `impl` with an effect outside, and the call itself does not show it, the change can be missed. When in doubt, compare with `cargo build`.
- It runs on Linux, macOS and Windows, and the tests run on all three. The times above are from Linux. On macOS and Windows only ripgrep was tried: the output was the same and the gain was small, because the project builds in 1 to 3 seconds anyway.
- If a proc macro uses the edited crate, the crates that use that macro may be compiled again too. On macOS and Windows this always happens, because the linker writes a new identity into every file.
- It works fully only for crates with `opt-level = 0`. It does not touch dependencies that are not members of the workspace.
- In theory, a trait that comes in through a private `use` can change the meaning of a method call in a visible generic body. The tool does not notice this.
- It cannot be used together with `RUSTC_WORKSPACE_WRAPPER`. If you alternate with plain `cargo build`, workspace crates are compiled twice.

## Trying settings

It tries settings one by one, measures them, and suggests only those that help.

### Use

In the project that you want to measure:

```bash
cargo speedup
```

If you like the result, have it written to `Cargo.toml` and `.cargo/config.toml`:

```bash
cargo speedup apply
```

Common options (`cargo speedup --help` shows all of them):

| Option | Meaning |
|---|---|
| `--mode check` / `--mode test` | Measures `cargo check` or `cargo test --no-run` instead of `cargo build` |
| `--optimize cold` | Improves builds from scratch instead of builds after an edit |
| `--edit src/foo.rs` | Chooses the file to edit in the trial |
| `--only mold,line-tables` | Tries only these settings |
| `-- -p app` | Everything after `--` is passed to Cargo in each build |

### The settings

| Name | What it does |
|---|---|
| `deps-no-debug` | Turns off debug information for dependencies |
| `line-tables` | Keeps only line numbers |
| `no-debug` | Turns off debug information completely |
| `split-debuginfo` | Keeps debug information outside the binary (Linux) |
| `fast-macros` | Optimizes proc macros and build scripts |
| `mold`, `wild` | Other linkers (Linux, if installed) |
| `rust-lld` | Another linker (Windows MSVC) |
| `parallel-frontend`, `cranelift` | Only with `cargo +nightly speedup` |

### How it measures

1. It copies the project to `target/cargo-speedup/`. Your source files do not change unless you say `apply`.
2. It picks the file that changes most often in the Git history, and really changes a function in it in every round. `touch` would mislead, because the content stays the same.
3. For each setting it makes one clean build, then builds the edits in turns with your current settings. That way a machine that gets slower or faster over time does not spoil the result.
4. It combines the winners, starting with the best, and leaves out any that add nothing.
5. It measures the chosen combination again from scratch. If the gain does not repeat, it suggests nothing.

A difference below 5%, or one that does not show in at least four fifths of the rounds, does not count as a gain. Settings that slow down a clean build by more than 20% are not chosen.

### Sample results

Linux with 4 cores, Rust 1.97, `mold` 2.30. The times are from the final check, and the clean build is a single measurement.

| Project | Command | Chosen | After an edit | Clean build |
|---|---|---|---|---|
| ripgrep | `build` | `no-debug` | 0.98 → 0.89 s (9%) | 10.8 → 8.2 s (24%) |
| bat | `build` | `line-tables` | 0.99 → 0.88 s (11%) | 42.3 → 36.9 s (13%) |
| axum | `test`, `-p axum` | `line-tables` | 3.29 → 2.88 s (12%) | 44.3 → 41.4 s (7%) |

### Limits of measuring

- It takes long, because each setting builds the project from scratch. Do not run other heavy work on the machine meanwhile.
- The clean build is measured once per setting, so small differences there are not certain.
- Only the `dev` profile and the machine's own target are supported.
- `path` dependencies outside the workspace are not supported.
- Wrappers such as `sccache` are turned off while measuring.
- The linker setting is written to `.cargo/config.toml`. If that file is in your repository, everybody on the team (and CI) needs that linker.
- On macOS and Windows it was tried only with a small test project.

## Tests

```bash
cargo test
```

Runs all tests and takes about a minute. The network is needed only if the dependencies have not been downloaded yet.

| File | Tests | What they check |
|---|---|---|
| `src/*.rs` | 27 unit tests | The table below |
| `tests/build.rs` | 6 end-to-end tests | A program built with `cargo speedup build` prints the same as one built with `cargo build` |
| `tests/end_to_end.rs` | 3 end-to-end tests | Trying settings leaves the project files alone, `apply`, and undoing it |

The unit tests:

| Module | Tests | Subject |
|---|---|---|
| `interface` | 8 | Which changes other crates can see and which they cannot |
| `search` | 5 | Noise does not count as a gain, and settings are combined |
| `settings` | 5 | Comments and formatting survive when `Cargo.toml` is written |
| `rlib` | 2 | Changing the metadata in libraries made by rustc |
| `build`, `cli` | 5 | Options and the output of `--explain` |
| `wrapper`, `project` | 2 | Backing off when compiler settings are not safe, and choosing the file to edit |

`tests/build.rs` builds a small workspace, including a proc macro, with both tools and tries the following:

- changes to function bodies, `Drop`, generics, `#[inline]`, `const fn`, types and `include_str!`
- new private functions, types, constants and `impl` blocks
- compile errors and their fixes, and showing warnings again
- a full build by itself after an instance of generic code disappears
- the `check` and `test` commands, with incremental compilation on and off

CI runs these on every push on Linux, macOS and Windows, and on Linux also with the oldest supported version (Rust 1.89). Then it runs `./demo.sh`, which fails if the two programs print something different.

### In real projects

These scripts download the project to `target/bench/` and compare the two tools. They need Linux, and rust-analyzer also needs Rust 1.101. Do not run other work on the machine while measuring.

```bash
bench/ripgrep.sh
```

```bash
bench/rust-analyzer.sh edits
```

```bash
bench/rust-analyzer.sh commits
```

| Script | What it does | Time | Last result |
|---|---|---|---|
| `ripgrep.sh` | Compares the output for 40 real commits and runs ripgrep's own tests | ~4 min | 40/40 the same, 1389 tests passed |
| `rust-analyzer.sh edits` | Measures 5 edits three times each | ~10 min | 15/15 the same, 48 to 87% faster |
| `rust-analyzer.sh commits` | Measures 16 commits in a row | ~20 min | 16/16 the same, 7% faster in total |

The raw output is in [`bench/results`](../bench/results).
