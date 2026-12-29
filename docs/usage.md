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

- Use plain `cargo build` for releases and in CI.
- In skipped crates, debug information and panic line numbers of generic and inline code can stay old until the next full build.
- Rarely, an instance of generic code that a dependent crate uses disappears. The linker notices, and the tool makes a full build by itself, which takes longer than usual.
- If a macro call in a body produces an `impl` with an effect outside, and the call itself does not show it, the change can be missed. When in doubt, compare with `cargo build`.
- It runs on Linux, macOS and Windows. The times above are from Linux.
- If a proc macro uses the edited crate, the crates that use that macro may be compiled again too. On macOS and Windows this always happens, because the linker writes a new identity into every file.
- It works fully only for crates with `opt-level = 0`. It does not touch dependencies that are not members of the workspace.
- In theory, a trait that comes in through a private `use` can change the meaning of a method call in a visible generic body. The tool does not notice this.
- It cannot be used together with `RUSTC_WORKSPACE_WRAPPER`. If you alternate with plain `cargo build`, workspace crates are compiled twice.

## Building on another machine

Another machine compiles, and this one links and runs. The other machine is called the server here:

```bash
cargo speedup run --remote myserver
```

`myserver` is a name from your `~/.ssh/config`. `build`, `check`, `run` and `test` work. Crates that an edit cannot affect are skipped on the server too, and `--explain` shows them.

It takes the compile load off your machine. It is faster only when the server is clearly faster than your machine, or when your machine is busy. [The numbers](#results-of-remote-builds) show a case in which building locally is faster.

```mermaid
flowchart TD
    A[Changed files go to the server] --> B[The server compiles]
    B --> C{Which option?}
    C -- "--link here" --> D[This machine fetches the compiled code and links]
    C -- "--link there" --> E[The server links, this machine fetches the program]
    C -- "--run-there" --> F[The server links and runs]
    D --> G[Programs and tests run on this machine]
    E --> G
```

| Option | Meaning | Default |
|---|---|---|
| `--remote <host>` | Compiles on this server. `--remote=` with nothing after it builds locally | The variable `CARGO_SPEEDUP_REMOTE`, if it is set |
| `--link here` | The server compiles, and this machine links with its own `cc` | When the two machines have different platforms |
| `--link there` | The server links as well, and the finished program is fetched | When both machines have the same platform |
| `--run-there` | For `run` and `test`: programs and tests are built for the server and run there. Nothing is fetched. Cannot be combined with `--link` | Off |

The options go before a `--`. Finished programs are in `target/<platform>/debug/`, for example `target/aarch64-apple-darwin/debug/`.

### What is needed

Both machines run Linux or macOS, and the project is in a Git repository.

- **Server:** SSH access with a key, `rsync`, a C compiler (`cc`), cargo-speedup in the same version, the same Rust release, and the target of your machine (`rustup target add`). With `--run-there` the target is not needed.
- **This machine:** `ssh`, `rsync`, `git` and, for linking, `cc`. On a Mac, `cc` comes with the Xcode command line tools.

The tool installs nothing on the server. If something is missing on the server, it stops and says how to install it: with the command for what comes from Rust, with an example for Debian and Ubuntu for `cc` and `rsync`, and with a download link for Zig. An old version of rustup may install by itself the toolchain that a project names.

### SSH

The tool calls `ssh` and uses your `~/.ssh/config`. It opens no port and no tunnel of its own. The connection stays open for 60 seconds after a build, so that the next one starts faster. The connection is ready when `ssh myserver` works without a question. Some examples:

```text
# Tailscale: the name of the machine in your tailnet
Host myserver
    HostName buildbox
    User me

# WireGuard: the address of the machine in the tunnel
Host myserver
    HostName 10.0.0.2
    User me

# Cloudflare Tunnel: needs cloudflared on this machine
Host myserver
    HostName ssh.example.com
    User me
    ProxyCommand cloudflared access ssh --hostname %h
```

### Trust

The server runs the build scripts and proc macros of your project, and what it sends back is linked and run on your machine. Use only a server that you trust as much as your own machine.

### C code and Zig

When a Linux server builds for a Mac, crates with C code need [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) and [Zig](https://ziglang.org/download/) on the server. Projects without C code need neither. Zig must be on the `PATH` that a command over SSH gets, which is often shorter than the one in a terminal. `~/.cargo/bin` is always searched.

`--link there` needs both as well, with or without C code, whenever the platforms differ. It then works only for macOS programs.

For a Linux program on a server with another platform, crates with C code need a C cross compiler that is set up on the server, for example with `CC_<target>`. This applies to a Mac as the server and to a Linux server with another processor. The program itself is linked on your machine with its own `cc`.

Frameworks and Apple's own libraries need Apple's SDK, which only a Mac has. Programs that use them are linked on the Mac, which is the default. C code that includes headers of the SDK, such as those of a framework, must be built on a Mac.

### What is sent

The files of the Git checkout go to `~/.cache/cargo-speedup/` on the server, without `.git`, the target folder and what Git ignores. New files that Git does not know yet are sent too. The folder on the server can be deleted at any time when no build is running. The next build is then a full one.

- If Git ignores `Cargo.lock`, it is not sent, and the server picks its own versions of the dependencies. The tool warns about this.
- When Cargo on the server changes `Cargo.lock`, for example after you add a dependency, the change stays there. `cargo update --workspace` updates the file on your machine.
- A build script that asks Git gets no answer. `--version` of ripgrep, for example, then lacks the commit.
- Submodules and other repositories inside the checkout are refused with a message.
- Everything that the build needs must be in the checkout. The server downloads crates from the registry itself.

### Limits of remote builds

- Only stable Rust and the dev profile. Options such as `--release`, `--profile` and `--target` are refused.
- `RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS`, `CARGO_BUILD_RUSTFLAGS`, `CARGO_TARGET_*_RUSTFLAGS`, `CARGO_BUILD_TARGET` and `CARGO_PROFILE_*` of this machine are not passed on, and the tool warns when they are set.
- The tool passes on no other environment variables either, and does not warn about them. Build scripts and `env!` do not see them, nor do programs and tests with `--run-there`: `RUST_LOG=debug cargo speedup run --run-there` has no effect. Programs and tests that run on this machine get its variables as usual.
- Programs and tests that run on this machine do not get the variables that Cargo itself would set for them: those in `[env]` of `.cargo/config.toml`, and `CARGO_PKG_*`. `CARGO_MANIFEST_DIR` is set. `env!` in the code works for all of them.
- Cargo settings outside the checkout, such as `~/.cargo/config.toml`, are not passed on.
- `env!("CARGO_MANIFEST_DIR")` and `env!("CARGO_BIN_EXE_...")` name folders of the server in the finished program. Tests that use them to find files work with `--run-there`.
- Doc tests do not run. Tests of a proc macro run only when both machines have the same platform. With `--run-there` both run.
- `--quiet` does not reach the test programs. `cargo speedup test -- --quiet` does.
- For shared libraries that the project builds itself, no search path is set.
- With `--run-there`, Ctrl-C in a terminal stops the program on the server too. When input or output is redirected, the program may keep running there.
- With `--run-there`, a program that exits with 255 looks like a lost connection, because `ssh` uses the same code. The message names both.
- On a Linux server, rustc may warn that it cannot find `xcrun` when it builds for a Mac. The warning is harmless.
- The [limits of skipping](#limits-of-skipping) apply here too.

### Results of remote builds

ripgrep 15.1.0, dev profile, Rust 1.101, measured on 29 December 2026 with one run each. The Mac has an Apple M4. The server has an Intel Xeon X3440 at 2.53 GHz with 8 threads and is reached over SSH through a home internet connection. The crates were already downloaded. The times are for the whole command, including sending and fetching:

| | First build | Edit in `core` | Edit in `globset` | Edit in `grep-cli` |
|---|---|---|---|---|
| Mac, `cargo build` | 13.4 s | 0.8 s | 1.3 s | 1.0 s |
| Mac, `cargo speedup build` | 10.0 s | 0.8 s | 0.9 s | 1.1 s |
| Remote, linked on the Mac | 33.2 s | 3.6 s | 3.4 s | 3.3 s |
| Remote, `--link there` | 24.6 s | 5.6 s | 4.5 s | 4.1 s |

**Here the Mac alone is faster**, for the first build and after every edit. What the server saves is the compile load on the Mac.

The programs printed the same as the local build in five searches, except for the commit in `--version`. A small project and one with `ring`, which contains C code, printed the same too.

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

## Tests

```bash
cargo test
```

Runs all tests and takes a minute or two. The network is needed only if the dependencies have not been downloaded yet.

| File | Tests | What they check |
|---|---|---|
| `src/*.rs` | 47 unit tests | The table below |
| `tests/build.rs` | 6 end-to-end tests | A program built with `cargo speedup build` prints the same as one built with `cargo build` |
| `tests/end_to_end.rs` | 3 end-to-end tests | Trying settings leaves the project files alone, `apply`, and undoing it |
| `tests/remote.rs` | 52 end-to-end tests | A remote build makes the same program as a local one, and what is missing on the server is reported. Linux and macOS only, 8 of them only on macOS |

The unit tests:

| Module | Tests | Subject |
|---|---|---|
| `interface` | 8 | Which changes other crates can see and which they cannot |
| `search` | 5 | Noise does not count as a gain, and settings are combined |
| `settings` | 5 | Comments and formatting survive when `Cargo.toml` is written |
| `rlib` | 2 | Changing the metadata in libraries made by rustc |
| `build`, `cli` | 5 | Options and the output of `--explain` |
| `wrapper`, `project` | 4 | Backing off when compiler settings are not safe, making a full build after all, choosing the file to edit, and quoting for a shell |
| `remote`, `command_line` | 9 | Options of a remote build, reading the Cargo command, and which files are sent |
| `capture` | 7 | Recording a link step and repeating it on another machine |
| `serve` | 2 | The Cargo command on the server and its settings |

`tests/build.rs` builds a small workspace, including a proc macro, with both tools and tries the following:

- changes to function bodies, `Drop`, generics, `#[inline]`, `const fn`, types and `include_str!`
- new private functions, types, constants and `impl` blocks
- compile errors and their fixes, and showing warnings again
- a full build by itself after an instance of generic code disappears
- the `check` and `test` commands, with incremental compilation on and off

`tests/remote.rs` needs no server: a small script takes the place of `ssh` and runs the commands in another home folder. For the tests with C code, another script takes the place of `cargo-zigbuild`.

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
