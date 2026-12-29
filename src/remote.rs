//! The client of a remote build: another machine compiles, this one links.
//! The other machine's side is in `serve`.

use crate::capture::{self, Linked};
use crate::cli::LinkAt;
use crate::project::{canonical, cargo, lock, output, path_from, shell_quote, stdout};
use crate::zig;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value as Json;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Names the build machine when there is no `--remote`.
pub const HOST: &str = "CARGO_SPEEDUP_REMOTE";

/// Keeps one connection open for all the steps of a build, and for the next one.
const SSH_OPTIONS: [&str; 6] = [
    "-o",
    "ControlMaster=auto",
    "-o",
    "ControlPersist=60",
    "-o",
    "ControlPath=~/.ssh/cargo-speedup-%C",
];

/// Starts a command on the build machine that needs Rust: rustup puts its folder
/// on the PATH only in shells that a person uses. `env`, as not every login
/// shell knows `NAME=value command`.
const WITH_RUST: &str = r#"env PATH="$HOME/.cargo/bin:$PATH""#;

/// Cargo options that would change what is built, or where to.
const UNSUPPORTED: [&str; 8] = [
    "--release",
    "-r",
    "--profile",
    "--target",
    "--target-dir",
    "--manifest-path",
    "-m",
    "--message-format",
];

/// Cargo options whose value may be the next argument.
const WITH_VALUE: [&str; 20] = [
    "--package",
    "-p",
    "--exclude",
    "--bin",
    "--example",
    "--test",
    "--bench",
    "--features",
    "-F",
    "--jobs",
    "-j",
    "--color",
    "--config",
    "-Z",
    "--profile",
    "--target",
    "--target-dir",
    "--manifest-path",
    "-m",
    "--message-format",
];

/// With one of these, `cargo test` leaves out the doc tests.
const TEST_TARGETS: [&str; 10] = [
    "--lib",
    "--bins",
    "--bin",
    "--examples",
    "--example",
    "--tests",
    "--test",
    "--benches",
    "--bench",
    "--all-targets",
];

/// `ssh` exits with this when it, and not the command, failed.
const SSH_FAILED: i32 = 255;
/// A shell exits with this when there is no such program, and rsync passes it on.
const NOT_FOUND: i32 = 127;
/// Cargo exits with this when tests failed.
const TESTS_FAILED: i32 = 101;
/// How much of a hash names a project or a host: enough to tell them apart.
const HASH_DIGITS: usize = 16;

#[derive(Debug)]
pub struct Remote {
    pub host: String,
    pub link_at: Option<LinkAt>,
    pub run_there: bool,
}

/// Splits our options from Cargo's. Without a host, the build is a local one.
pub fn take_options(
    args: &[String],
    env_host: Option<String>,
) -> Result<(Option<Remote>, Vec<String>)> {
    let (mut host, mut link_at, mut run_there) = (env_host, None, false);
    let is_run = args.first().is_some_and(|command| command == "run");
    let mut rest: Vec<String> = Vec::new();
    let mut args = args.iter().cloned();
    while let Some(arg) = args.next() {
        // Cargo reads no options after the first argument of the program.
        let starts_program_args =
            is_run && !is_option(&arg) && rest.last().is_some_and(|before| !needs_value(before));
        if arg == "--" || starts_program_args {
            rest.push(arg);
            rest.extend(args);
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next())
                .with_context(|| format!("{name} needs a value"))
        };
        match name {
            "--remote" => host = Some(value()?),
            "--link" => link_at = Some(LinkAt::parse(&value()?)?),
            "--run-there" if inline.is_none() => run_there = true,
            _ => rest.push(arg),
        }
    }
    let Some(host) = host.filter(|h| !h.is_empty()) else {
        if link_at.is_some() || run_there {
            bail!("--link and --run-there need --remote <HOST>");
        }
        return Ok((None, rest));
    };
    if host.starts_with('-') || host.contains(char::is_whitespace) {
        bail!("`{host}` is not the name of an SSH host");
    }
    let remote = Remote {
        host,
        link_at,
        run_there,
    };
    Ok((Some(remote), rest))
}

/// A Cargo command, read the way Cargo reads it.
struct CommandLine {
    /// `build`, `check`, `run` or `test`.
    command: String,
    options: Vec<CargoOption>,
    /// The command for the build machine.
    args_there: Vec<String>,
    /// What the program or each test program gets.
    program_args: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CargoOption {
    name: String,
    value: Option<String>,
}

impl CargoOption {
    /// If its value is the next argument.
    fn needs_value(&self) -> bool {
        self.value.is_none() && WITH_VALUE.contains(&self.name.as_str())
    }
}

impl CommandLine {
    fn parse(args: &[String]) -> Result<Self> {
        let (command, rest) = args.split_first().context("no Cargo command")?;
        let is_run = command == "run";
        let mut options = Vec::new();
        let mut args_of_build = vec!["build".to_string()];
        let mut program_args = Vec::new();
        let mut rest = rest.iter().cloned();
        while let Some(arg) = rest.next() {
            if arg == "--" {
                program_args.extend(rest);
                break;
            }
            if !is_option(&arg) {
                program_args.push(arg);
                if is_run {
                    // Cargo reads no options after the first argument of the program.
                    program_args.extend(rest);
                    break;
                }
                continue; // the name of a test, which goes to the test programs
            }
            options.extend(read_options(&arg));
            args_of_build.push(arg);
            if let Some(last) = options.last_mut()
                && last.needs_value()
            {
                last.value = rest.next();
                args_of_build.extend(last.value.clone());
            }
        }
        Ok(Self {
            command: command.clone(),
            options,
            // Cargo reports what is wrong with the rest, so it gets all of it.
            args_there: if is_run { args_of_build } else { args.to_vec() },
            program_args,
        })
    }

    fn has(&self, name: &str) -> bool {
        self.options.iter().any(|o| o.name == name)
    }

    /// Settles which program `run` means, as far as that is clear before the build.
    fn choose_program(&mut self, metadata: &Json) -> Result<()> {
        let names_program = |o: &&CargoOption| o.name == "--bin" || o.name == "--example";
        let named: BTreeSet<_> = self.options.iter().filter(names_program).collect();
        if named.len() > 1 {
            let names = named.iter().filter_map(|o| o.value.as_deref());
            return Err(several_programs(names));
        }
        if !named.is_empty() {
            return Ok(());
        }
        let Some(packages) = self.packages(metadata) else {
            return Ok(());
        };
        let defaults = packages.iter().filter_map(|p| p["default_run"].as_str());
        if let [name] = defaults.collect::<Vec<_>>().as_slice() {
            self.build_only(name);
            return Ok(());
        }
        let targets = packages.iter().filter_map(|p| p["targets"].as_array());
        let is_program = |target: &&Json| {
            let kinds = target["kind"].as_array();
            kinds.is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
        };
        let programs: Vec<_> = targets.flatten().filter(is_program).collect();
        refuse_unless_one(&programs)?;
        // Cargo leaves out a program without its `required-features` silently,
        // unless it is asked for by name.
        let name = programs.first().and_then(|p| p["name"].as_str());
        self.build_only(name.context("a program without a name")?);
        Ok(())
    }

    fn build_only(&mut self, program: &str) {
        let options = ["--bin", program].map(str::to_string);
        self.args_there.extend(options);
    }

    /// The packages that the command is for, unless only Cargo can tell.
    fn packages<'a>(&self, metadata: &'a Json) -> Option<Vec<&'a Json>> {
        let all = metadata["packages"].as_array()?;
        let wanted: Vec<_> = self
            .options
            .iter()
            .filter(|o| o.name == "--package" || o.name == "-p")
            .collect();
        if wanted.is_empty() {
            let default = metadata["workspace_default_members"].as_array()?;
            return Some(all.iter().filter(|p| default.contains(&p["id"])).collect());
        }
        let find = |option: &CargoOption| {
            let spec = option.value.as_deref()?;
            all.iter().find(|p| p["name"] == spec)
        };
        wanted.into_iter().map(find).collect()
    }
}

/// Cargo on this machine answers this one. `args` starts with the Cargo command.
pub fn asks_for_help(args: &[String]) -> Result<bool> {
    let line = CommandLine::parse(args)?;
    Ok(line.has("--help") || line.has("-h"))
}

fn is_option(arg: &str) -> bool {
    arg.starts_with('-') && arg != "-"
}

/// If the argument after `arg` is the value of an option in it.
fn needs_value(arg: &str) -> bool {
    is_option(arg) && read_options(arg).last().is_some_and(|o| o.needs_value())
}

/// The options in one argument, which may be short ones in a row, like `-qp app`.
fn read_options(arg: &str) -> Vec<CargoOption> {
    if arg.starts_with("--") {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg, None),
        };
        let name = name.to_string();
        return vec![CargoOption { name, value }];
    }
    let mut options = Vec::new();
    let mut letters = arg.chars().skip(1); // the `-`
    while let Some(letter) = letters.next() {
        let name = format!("-{letter}");
        let mut value = None;
        if WITH_VALUE.contains(&name.as_str()) {
            let rest: String = letters.by_ref().collect();
            let rest = rest.strip_prefix('=').unwrap_or(&rest);
            value = Some(rest.to_string()).filter(|v| !v.is_empty());
        }
        options.push(CargoOption { name, value });
    }
    options
}

/// `programs` are targets of `cargo metadata` or products of the build machine.
fn refuse_unless_one(programs: &[&Json]) -> Result<()> {
    match programs.len() {
        0 => bail!("there is no program to run"),
        1 => Ok(()),
        _ => Err(several_programs(
            programs.iter().filter_map(|p| p["name"].as_str()),
        )),
    }
}

fn several_programs<'a>(names: impl Iterator<Item = &'a str>) -> anyhow::Error {
    let mut names: Vec<_> = names.collect();
    names.sort();
    anyhow!(
        "there is more than one program to run: {}. \
         Choose one with `--bin <NAME>`, `--example <NAME>` or `-p <PACKAGE>`",
        names.join(", ")
    )
}

/// Builds on the remote machine, runs programs and tests here, and returns the
/// exit code for the user. `args` starts with the Cargo command.
pub fn run(remote: &Remote, args: &[String]) -> Result<i32> {
    let mut line = CommandLine::parse(args)?;
    refuse_unsupported(remote, &line)?;
    let checkout = Checkout::find()?;
    // There, Cargo picks the program itself.
    if line.command == "run" && !remote.run_there {
        line.choose_program(&checkout.metadata)?;
    }
    let rust = Rust::find()?;
    warn_about_unsent_settings(&checkout);
    if remote.run_there {
        return run_there(remote, &checkout, &rust, args);
    }
    // This gives the locks back: a program may run for hours, and the next
    // build must not wait for it.
    let products = match build(remote, &checkout, &rust, &line)? {
        Built::Products(products) => products,
        Built::Failed(code) => return Ok(code),
    };
    match line.command.as_str() {
        "run" => {
            let product = products.first().context("no program")?;
            let mut program = program(&checkout, &rust, product)?;
            let status = program.args(&line.program_args).status();
            let status = status.with_context(|| format!("could not run {program:?}"))?;
            Ok(status.code().unwrap_or(1))
        }
        "test" if !line.has("--no-run") => run_tests(&checkout, &rust, &line, products),
        _ => Ok(0),
    }
}

enum Built {
    /// What the command is about, now in the target folder.
    Products(Vec<Json>),
    /// The exit code; the user knows why.
    Failed(i32),
}

/// The project on the build machine with its source sent, and the locks that
/// keep other builds from changing it.
struct Sent<'a> {
    server: Server<'a>,
    local_dir: PathBuf,
    _locks: [File; 2],
}

fn send_source<'a>(remote: &'a Remote, checkout: &'a Checkout) -> Result<Sent<'a>> {
    let local_dir = checkout.target_dir.join("cargo-speedup-remote");
    create_target_dir(&checkout.target_dir)?;
    fs::create_dir_all(&local_dir)?;
    fs::create_dir_all(&checkout.state_dir)?;
    // The first is for the folder on the server, which workspaces of one
    // checkout share. The second is for the target folder, which checkouts may
    // share. Always in this order, or two builds could wait for each other.
    let checkout_lock = lock(&checkout.state_dir.join("lock"))?;
    let target_lock = lock(&local_dir.join("lock"))?;

    let server = Server {
        host: &remote.host,
        dir: checkout.dir_on_server()?,
        cwd: &checkout.cwd,
        toolchain: None,
        thaw: false,
    };
    server.send(checkout)?;
    Ok(Sent {
        server,
        local_dir,
        _locks: [checkout_lock, target_lock],
    })
}

/// Lets Cargo on the build machine do the whole command, running included.
/// Holds the locks until it ends, as Cargo builds and runs in one step.
fn run_there(remote: &Remote, checkout: &Checkout, rust: &Rust, args: &[String]) -> Result<i32> {
    let mut sent = send_source(remote, checkout)?;
    // Nothing is built for this platform, so its standard library is not needed.
    let found = sent.server.find_rust(rust, None)?;
    sent.server.require_c_compiler(&found)?;
    sent.server.run_cargo(args)
}

fn build(remote: &Remote, checkout: &Checkout, rust: &Rust, line: &CommandLine) -> Result<Built> {
    let Sent {
        mut server,
        local_dir,
        _locks,
    } = send_source(remote, checkout)?;
    let has_same_platform = server.prepare(rust, remote.link_at)?;
    let link_at = match remote.link_at {
        Some(LinkAt::There) if !has_same_platform => {
            server.require_zig(rust)?;
            LinkAt::There
        }
        Some(wanted) => wanted,
        None if has_same_platform => LinkAt::There,
        None => LinkAt::Here,
    };
    loop {
        let answer = server.build(&rust.host, link_at, &line.args_there)?;
        let code = answer["code"].as_i64().context("no exit code")?;
        if code != 0 {
            return Ok(Built::Failed(i32::try_from(code)?));
        }
        let made = answer["made"].as_array().context("no list of files")?;
        let of_kind = |kind: &'static str| made.iter().filter(move |p| p["kind"] == kind).cloned();
        let mut only_there = Vec::new();
        let products = match line.command.as_str() {
            "run" => {
                let programs: Vec<_> = of_kind("bin").collect();
                refuse_unless_one(&programs.iter().collect::<Vec<_>>())?;
                programs
            }
            "test" => {
                let runs_here = |p: &Json| has_same_platform || rust.is_target_of(p);
                let (here, there) = of_kind("test").partition(runs_here);
                only_there = there;
                here
            }
            _ => made.clone(),
        };
        match finish(&server, &checkout.target_dir, &local_dir, &products)? {
            Linked::Done => {
                if !only_there.is_empty() {
                    let names = only_there.iter().filter_map(|p| p["name"].as_str());
                    eprintln!(
                        "cargo-speedup: tests of proc macros are built for the build machine \
                         and were not run: {}",
                        names.collect::<Vec<_>>().join(", ")
                    );
                }
                return Ok(Built::Products(products));
            }
            // As in a local build: the metadata that was kept there may promise
            // an instance of a generic function that is gone now.
            Linked::UndefinedSymbols(_) if !server.thaw => {
                eprintln!("cargo-speedup: a full rebuild is needed after all; retrying");
                server.thaw = true;
            }
            Linked::UndefinedSymbols(output) => {
                eprint!("{output}");
                return Ok(Built::Failed(1));
            }
            Linked::Failed { code, output } => {
                eprint!("{output}");
                return Ok(Built::Failed(code));
            }
        }
    }
}

/// Runs the test programs one after the other, each in the folder of its package.
fn run_tests(
    checkout: &Checkout,
    rust: &Rust,
    line: &CommandLine,
    mut tests: Vec<Json>,
) -> Result<i32> {
    // They come in the order in which they were compiled, which changes.
    tests.sort_by_key(|test| {
        let fields = ["package_dir", "name", "file"];
        fields.map(|field| test[field].to_string())
    });
    let mut code = 0;
    for test in &tests {
        let mut program = program(checkout, rust, test)?;
        let name = program.get_program().display().to_string();
        eprintln!("cargo-speedup: running {name}");
        program.current_dir(checkout.package_dir(test)?);
        let status = program.args(&line.program_args).status();
        let status = status.with_context(|| format!("could not run {name}"))?;
        if status.success() {
            continue;
        }
        eprintln!("error: the test program {name} failed ({status})");
        if !line.has("--no-fail-fast") {
            // Like Cargo, as a program with its own `main` may use another code.
            return Ok(status.code().unwrap_or(TESTS_FAILED));
        }
        code = TESTS_FAILED;
    }
    if !TEST_TARGETS.iter().any(|name| line.has(name)) {
        eprintln!("cargo-speedup: doc tests do not run in a remote build");
    }
    Ok(code)
}

/// Prepares to run a product of the build that is in the target folder.
fn program(checkout: &Checkout, rust: &Rust, product: &Json) -> Result<Command> {
    let mut program = Command::new(local_path(&checkout.target_dir, product)?);
    program.env("CARGO_MANIFEST_DIR", checkout.package_dir(product)?);
    if !rust.is_target_of(product) {
        // The tests of a proc macro use the standard library as a shared one.
        let (name, value) = library_path()?;
        program.env(name, value);
    }
    Ok(program)
}

/// The variable that lets a program find the shared libraries of Rust.
fn library_path() -> Result<(&'static str, OsString)> {
    let rust_libs = stdout(Command::new("rustc").args(["--print", "target-libdir"]))?;
    let mut folders = vec![PathBuf::from(rust_libs.trim_end())];
    let name = if cfg!(target_os = "macos") {
        "DYLD_FALLBACK_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    };
    match std::env::var_os(name) {
        Some(set) => folders.extend(std::env::split_paths(&set)),
        // What macOS uses as long as the variable is not set.
        None if cfg!(target_os = "macos") => {
            folders.extend(["/usr/local/lib".into(), "/usr/lib".into()]);
        }
        None => {}
    }
    Ok((name, std::env::join_paths(folders)?))
}

fn refuse_unsupported(remote: &Remote, line: &CommandLine) -> Result<()> {
    if cfg!(windows) {
        bail!("remote builds are not supported on Windows");
    }
    if remote.run_there {
        let command = &line.command;
        if command != "run" && command != "test" {
            bail!("--run-there is not supported with `{command}`: it is for `run` and `test`");
        }
        if remote.link_at.is_some() {
            bail!("--link is not supported with --run-there, which links on the build machine");
        }
    } else if line.command == "test" && line.has("--doc") {
        bail!("doc tests are not supported in a remote build; use `--remote=` to run them here");
    }
    if let Some(name) = UNSUPPORTED.iter().find(|name| line.has(name)) {
        bail!(
            "`{name}` is not supported in a remote build, which makes the dev profile \
             for this machine; use `--remote=` to build here"
        );
    }
    Ok(())
}

/// Says which settings of this machine the other one does not get.
fn warn_about_unsent_settings(checkout: &Checkout) {
    let set = std::env::vars_os().filter(|(_, value)| !value.is_empty());
    let mut settings = unsent_variables(set.map(|(name, _)| name));
    if checkout.ignores_lock_file {
        settings.push(
            "Cargo.lock, which Git ignores (the build machine picks its own dependency versions)"
                .to_string(),
        );
    }
    if !settings.is_empty() {
        eprintln!(
            "warning: not sent to the build machine: {}",
            settings.join(", ")
        );
    }
}

/// The variables among `names` that change what Cargo builds.
fn unsent_variables(names: impl Iterator<Item = OsString>) -> Vec<String> {
    let changes_the_build = |name: &String| {
        let is_global = [
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_BUILD_RUSTFLAGS",
            "CARGO_BUILD_TARGET",
        ]
        .contains(&name.as_str());
        let is_for_a_target = name.starts_with("CARGO_TARGET_") && name.ends_with("_RUSTFLAGS");
        is_global || is_for_a_target || name.starts_with("CARGO_PROFILE_")
    };
    let names = names.filter_map(|name| name.into_string().ok());
    let mut found: Vec<_> = names.filter(changes_the_build).collect();
    found.sort();
    found
}

/// The Git working tree that the command runs in.
struct Checkout {
    root: PathBuf,
    /// Where the command runs, relative to `root`.
    cwd: String,
    target_dir: PathBuf,
    /// What `cargo metadata` says about the workspace.
    metadata: Json,
    /// Our folder in Git's own one, which belongs to just this working tree.
    state_dir: PathBuf,
    ignores_lock_file: bool,
}

impl Checkout {
    fn find() -> Result<Self> {
        // Only Git knows which files are private to this machine.
        let found = stdout(Command::new("git").args([
            "rev-parse",
            "--absolute-git-dir",
            "--show-toplevel",
            "--show-prefix",
        ]))
        .context("a remote build needs a Git repository")?;
        let mut lines = found.lines();
        let git_dir = Path::new(lines.next().context("no Git folder")?);
        let root = canonical(Path::new(lines.next().context("no top level")?))?;
        let cwd = lines.next().unwrap_or_default().to_string();
        refuse_inner_repositories(&root)?;
        let metadata = stdout(cargo().args(["metadata", "--format-version=1", "--no-deps"]))?;
        let metadata: Json = serde_json::from_str(&metadata)?;
        let target_dir = metadata["target_directory"].as_str();
        let workspace = metadata["workspace_root"].as_str();
        let lock_file = Path::new(workspace.context("no workspace root")?).join("Cargo.lock");
        let mut check_ignore = Command::new("git");
        check_ignore.args(["check-ignore", "-q"]).arg(&lock_file);
        Ok(Self {
            state_dir: git_dir.join("cargo-speedup"),
            ignores_lock_file: lock_file.is_file() && output(&mut check_ignore).is_ok(),
            root,
            cwd,
            target_dir: target_dir.context("no target directory")?.into(),
            metadata,
        })
    }

    /// The folder on this machine of the package that `product` belongs to.
    fn package_dir(&self, product: &Json) -> Result<PathBuf> {
        let below_root = product["package_dir"].as_str().context("no package")?;
        // Joining an empty path would leave a `/` at the end.
        Ok(self.root.join(below_root).components().collect())
    }

    /// Relative to the home folder, which is where SSH starts. Another machine
    /// may have the same path and the same account there, so the path is not enough.
    fn dir_on_server(&self) -> Result<String> {
        let id = self.id()?;
        let path = self.root.as_os_str().as_encoded_bytes();
        let hash = short_hash(&[path, b"\0", id.as_bytes()].concat());
        Ok(format!(".cache/cargo-speedup/{hash}"))
    }

    /// A random name that this checkout keeps. Needs the lock of the checkout.
    fn id(&self) -> Result<String> {
        let file = self.state_dir.join("id");
        if file.exists() {
            let id = fs::read_to_string(&file).with_context(|| file.display().to_string())?;
            // A crash of the machine can leave an empty file.
            if id.len() == HASH_DIGITS {
                return Ok(id);
            }
        }
        // The standard library has no other source of random numbers.
        let random = RandomState::new().hash_one(&self.root);
        let id = short_hash(&random.to_le_bytes());
        let part = file.with_extension("part");
        fs::write(&part, &id)?;
        fs::rename(part, &file).with_context(|| file.display().to_string())?;
        Ok(id)
    }
}

/// What must stay on this machine: the one source for the list that rsync gets
/// and for our own list of what is sent.
struct Excluded {
    /// Relative to the checkout. A `/` at the end means just a folder.
    paths: Names,
}

impl Excluded {
    fn find(checkout: &Checkout) -> Result<Self> {
        let ignored = git(
            &checkout.root,
            &["-oi", "--exclude-standard", "--directory", "-z"],
        )?;
        let mut paths = names(&ignored);
        // The user may not have told Git to ignore this one.
        if let Ok(target) = canonical(&checkout.target_dir)?.strip_prefix(&checkout.root) {
            paths.insert(target.as_os_str().as_encoded_bytes().to_vec());
        }
        Ok(Self { paths })
    }

    fn patterns(&self) -> Vec<u8> {
        // Git never lists its own folders, not even one in a subfolder.
        let mut patterns = b".git\0".to_vec();
        for path in &self.paths {
            patterns.extend(exclude_pattern(path));
        }
        patterns
    }

    fn contains(&self, path: &[u8], is_folder: bool) -> bool {
        let name = path.rsplit(|byte| *byte == b'/').next();
        name == Some(b".git")
            || self.paths.contains(path)
            || is_folder && self.paths.contains(&[path, b"/"].concat())
    }
}

/// The files and symlinks that are sent, relative to `root`, with their names
/// as they are on disk: Git may know a file by another one, or know one that
/// is not here.
fn files_below(root: &Path, excluded: &Excluded) -> Result<Names> {
    let mut files = Names::new();
    let mut folders = vec![Vec::new()];
    while let Some(folder) = folders.pop() {
        let folder_on_disk = root.join(path_from(&folder));
        let entries =
            fs::read_dir(&folder_on_disk).with_context(|| folder_on_disk.display().to_string())?;
        for entry in entries {
            let entry = entry?;
            let mut path = folder.clone();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend(entry.file_name().as_encoded_bytes());
            let is_folder = entry.file_type()?.is_dir();
            if excluded.contains(&path, is_folder) {
                continue;
            }
            if is_folder {
                folders.push(path);
            } else {
                files.insert(path);
            }
        }
    }
    Ok(files)
}

fn short_hash(name: &[u8]) -> String {
    let hash = blake3::hash(name).to_string();
    hash[..HASH_DIGITS].to_string()
}

/// Names of files, which are not always UTF-8.
type Names = BTreeSet<Vec<u8>>;

fn names(list: &[u8]) -> Names {
    entries(list).map(<[u8]>::to_vec).collect()
}

/// Reads a list of `write_names`; without the file it is empty.
fn read_names(file: &Path) -> Result<Names> {
    if !file.exists() {
        return Ok(Names::new());
    }
    Ok(names(&fs::read(file)?))
}

fn write_names(file: &Path, names: &Names) -> Result<()> {
    let mut list = Vec::new();
    for name in names {
        list.extend(name);
        list.push(0);
    }
    // A list that is cut off would forget files.
    let part = file.with_extension("part");
    fs::write(&part, list)?;
    fs::rename(part, file).with_context(|| file.display().to_string())
}

/// Runs `git ls-files`, for the paths below `root`.
fn git(root: &Path, options: &[&str]) -> Result<Vec<u8>> {
    let mut git = Command::new("git");
    // rsync compares names byte by byte, so Git must not normalize them.
    git.args(["-c", "core.precomposeunicode=false", "ls-files"]);
    output(git.current_dir(root).args(options))
}

/// The entries of a list that Git wrote with `-z`.
fn entries(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| *byte == 0).filter(|e| !e.is_empty())
}

/// Git does not say which files another repository ignores, so a secret in one
/// would be sent.
fn refuse_inner_repositories(root: &Path) -> Result<()> {
    if root.join(".gitmodules").exists() {
        bail!("remote builds do not support Git submodules yet");
    }
    let untracked = git(root, &["-o", "--exclude-standard", "-z"])?;
    let untracked = entries(&untracked).find(|path| path.ends_with(b"/"));
    let tracked = git(root, &["-s", "-z"])?;
    // The mode of a commit of another repository.
    let tracked = entries(&tracked).find(|entry| entry.starts_with(b"160000 "));
    if let Some(inner) = untracked.or(tracked) {
        bail!(
            "remote builds do not support a Git repository inside another one: {}\n\
             If the build does not need it, let Git ignore that folder. \
             Or use `--remote=` to build here",
            String::from_utf8_lossy(inner)
        );
    }
    Ok(())
}

/// One entry of an rsync exclude list, with a zero byte at its end, that
/// matches just this path.
fn exclude_pattern(path: &[u8]) -> Vec<u8> {
    let is_wildcard = |byte: &u8| b"*?[".contains(byte);
    // rsync only reads a backslash as an escape next to a wildcard.
    let needs_escapes = path.iter().any(is_wildcard);
    let mut pattern = b"/".to_vec();
    for byte in path {
        match byte {
            b'*' | b'?' | b'[' | b'\\' if needs_escapes => pattern.extend([b'\\', *byte]),
            _ => pattern.push(*byte),
        }
    }
    pattern.push(0);
    pattern
}

/// Creates the target folder as Cargo does. Cargo only marks a folder that it
/// creates itself, and without the mark local builds would skip no crates.
fn create_target_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        return Ok(());
    }
    fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    let mark = "Signature: 8a477f597d28d172789f06886806bc55\n\
                # This file is a cache directory tag created by cargo-speedup.\n\
                # For information about cache directory tags see https://bford.info/cachedir/\n";
    Ok(fs::write(dir.join("CACHEDIR.TAG"), mark)?)
}

/// The Rust that this machine uses for the project.
struct Rust {
    host: String,
    release: String,
    commit: String,
}

impl Rust {
    fn find() -> Result<Self> {
        let version = stdout(Command::new("rustc").arg("-vV"))?;
        let field = |name: &str| {
            let value = version.lines().find_map(|l| l.strip_prefix(name));
            value
                .map(str::to_string)
                .with_context(|| format!("no `{name}` in rustc -vV"))
        };
        let rust = Self {
            host: field("host: ")?,
            release: field("release: ")?,
            commit: field("commit-hash: ")?,
        };
        if rust.release.contains('-') {
            bail!("remote builds need stable Rust, not {}", rust.release);
        }
        Ok(rust)
    }

    /// If a product of the build is for this machine by design. What Cargo makes
    /// for the build machine is in another folder.
    fn is_target_of(&self, product: &Json) -> bool {
        let folder = Path::new("target").join(&self.host);
        let file = product["file"].as_str();
        file.is_some_and(|file| Path::new(file).starts_with(folder))
    }

    /// `check` is the answer of `remote-check`.
    fn is_same_as(&self, check: &Json) -> bool {
        check["release"] == self.release.as_str() && check["commit"] == self.commit.as_str()
    }
}

/// The project on the build machine.
struct Server<'a> {
    host: &'a str,
    dir: String,
    /// Where the command runs, relative to the source.
    cwd: &'a str,
    /// Used instead of the one that the project gets there by itself.
    toolchain: Option<String>,
    /// Makes the next build there forget the metadata that was kept.
    thaw: bool,
}

impl Server<'_> {
    /// Makes the source there the same as here.
    fn send(&self, checkout: &Checkout) -> Result<()> {
        let source = format!("{}/src", self.dir);
        let make = format!("mkdir -p {}", shell_quote(&source));
        let made = self.ssh(&make, Stdio::null())?;
        if !made.status.success() {
            bail!("could not create {source} on {}", self.host);
        }

        // What the last complete run sent, and what may be there as well since
        // a later run that was cut off.
        let name = format!("sent-{}", short_hash(self.host.as_bytes()));
        let complete = checkout.state_dir.join(name);
        let pending = complete.with_extension("pending");
        let last_sent = read_names(&complete)?;
        // An empty list tells as little as none.
        let is_first = last_sent.is_empty();
        let before = &last_sent | &read_names(&pending)?;
        let excluded = Excluded::find(checkout)?;
        let now = files_below(&checkout.root, &excluded)?;
        write_names(&pending, &(&before | &now))?;
        // Not on disk here any more, or ignored by Git since then.
        self.forget(&(&before - &now), &complete.with_extension("gone"))?;

        // Not below the target folder: `--run-there` leaves no build files in the
        // local one.
        let exclude_list = checkout.state_dir.join("exclude");
        fs::write(&exclude_list, excluded.patterns())?;
        let mut from = checkout.root.clone().into_os_string();
        from.push("/");
        let mut rsync = self.rsync();
        // Without `-t`: Cargo there compares times with those of its last
        // build, so a file that changed must be new by that machine's clock.
        // With `--force`, a folder that is in the way of a file goes, even with
        // files in it that a build script wrote there.
        rsync
            .args(["-rlpz", "--checksum", "--force"])
            .args(["--exclude", "/.git", "--from0", "--exclude-from"])
            .arg(&exclude_list)
            .arg(from)
            .arg(format!("{}:{source}/", self.host));
        if is_first {
            // Nothing is known yet about what is there. Later this would also
            // delete what build scripts write into the source.
            rsync.arg("--delete");
        }
        self.run_rsync(rsync)?;
        fs::remove_file(exclude_list)?;
        write_names(&complete, &now)?;
        Ok(fs::remove_file(pending)?)
    }

    /// Removes files from the source there. `list` is where to note them down.
    fn forget(&self, gone: &Names, list: &Path) -> Result<()> {
        if gone.is_empty() {
            return Ok(());
        }
        write_names(list, gone)?;
        let names = File::open(list)?;
        self.speedup(&["remote-forget", "--dir", &self.dir], names.into())?;
        Ok(fs::remove_file(list)?)
    }

    /// Finds a Rust there that is the same as ours, and returns what
    /// `remote-check` says about it. `extra_target` is what an installed one
    /// needs besides its own platform.
    fn find_rust(&mut self, rust: &Rust, extra_target: Option<&str>) -> Result<Json> {
        let release = &rust.release;
        let mut found = self.check(&[&rust.host])?;
        if !rust.is_same_as(&found) {
            self.toolchain = Some(release.clone());
            found = self.check(&[&rust.host])?;
        }
        if !rust.is_same_as(&found) {
            bail!(
                "{} does not have the same Rust, {release}. To install it:\n  {}",
                self.host,
                self.install_rust(release, extra_target)
            );
        }
        Ok(found)
    }

    /// Makes sure that the machine can build for our platform, and says if it
    /// has that platform too. `link_at` is what the user asked for.
    fn prepare(&mut self, rust: &Rust, link_at: Option<LinkAt>) -> Result<bool> {
        let (host, release, target) = (self.host, &rust.release, &rust.host);
        let found = self.find_rust(rust, Some(target))?;
        let has_same_platform = found["host"] == target.as_str();
        if link_at == Some(LinkAt::There) && !has_same_platform {
            // Before asking for the target, which would not help.
            zig::arch(target)?;
        }
        if found["has_target"] != true {
            let fix = match self.toolchain {
                Some(_) => self.install_rust(release, Some(target)),
                None => {
                    // The project may have a toolchain of its own.
                    let source = format!("{}/src/{}", self.dir, self.cwd);
                    self.rust_command(Some(&source), &format!("rustup target add {target}"))
                }
            };
            bail!("{host} cannot build for {target} yet. To install what is missing:\n  {fix}");
        }
        self.require_c_compiler(&found)?;
        Ok(has_same_platform)
    }

    /// The command that installs our Rust there. `extra_target` is what it
    /// needs besides its own platform.
    fn install_rust(&self, release: &str, extra_target: Option<&str>) -> String {
        let add = extra_target.map_or(String::new(), |target| format!(" -t {target}"));
        let install = format!("rustup toolchain install {release} --profile minimal{add}");
        self.rust_command(None, &install)
    }

    /// The line with which the user runs a command of Rust there, in `folder`
    /// or else in the home folder.
    fn rust_command(&self, folder: Option<&str>, command: &str) -> String {
        let enter = folder.map_or(String::new(), |f| format!("cd {} && ", shell_quote(f)));
        let there = format!("{enter}{WITH_RUST} {command}");
        format!("ssh {} {}", self.host, shell_quote(&there))
    }

    fn require_c_compiler(&self, found: &Json) -> Result<()> {
        let host = self.host;
        if found["has_cc"] != true {
            bail!(
                "{host} has no C compiler: build scripts and proc macros need `cc` there. \
                 To install it on Debian or Ubuntu, for example:\n  \
                 ssh -t {host} sudo apt install build-essential"
            );
        }
        Ok(())
    }

    /// Makes sure that the machine can link macOS programs without being a Mac.
    fn require_zig(&self, rust: &Rust) -> Result<()> {
        let host = self.host;
        if self.check(&["--zig", &rust.host])?["has_zig"] != true {
            bail!(
                "{host} cannot link programs for macOS yet: --link there needs cargo-zigbuild \
                 and Zig on it. To install cargo-zigbuild:\n  {}\n\
                 Zig must be on the PATH there. To get it: https://ziglang.org/download/",
                self.rust_command(None, "cargo install --locked cargo-zigbuild")
            );
        }
        Ok(())
    }

    /// `args` are a target and options of `remote-check`.
    fn check(&self, args: &[&str]) -> Result<Json> {
        let folders = ["remote-check", "--dir", &self.dir, "--cwd", self.cwd];
        let command = [&folders, args].concat();
        let answer = self.speedup(&command, Stdio::null())?;
        let (ours, theirs) = (env!("CARGO_PKG_VERSION"), &answer["version"]);
        if theirs != ours {
            bail!(
                "{} has cargo-speedup {theirs}, but this is {ours}; both must be the same. \
                 To install it:\n  {}",
                self.host,
                self.install_speedup()
            );
        }
        Ok(answer)
    }

    fn build(&self, target: &str, link_at: LinkAt, args: &[String]) -> Result<Json> {
        let link = match link_at {
            LinkAt::Here => "here",
            LinkAt::There => "there",
        };
        let mut command = vec![
            "remote-build",
            "--dir",
            &self.dir,
            "--cwd",
            self.cwd,
            "--target",
            target,
            "--link",
            link,
        ];
        if self.thaw {
            command.push("--thaw");
        }
        command.push("--");
        command.extend(args.iter().map(String::as_str));
        self.speedup(&command, Stdio::null())
    }

    /// The command that installs our own version there.
    fn install_speedup(&self) -> String {
        let install = format!(
            "cargo install --locked --git {} --tag v{}",
            env!("CARGO_PKG_REPOSITORY"),
            env!("CARGO_PKG_VERSION")
        );
        self.rust_command(None, &install)
    }

    /// Runs `cargo-speedup` there and reads the last line that it prints.
    fn speedup(&self, args: &[&str], stdin: Stdio) -> Result<Json> {
        let mut command = format!("{} cargo-speedup", self.env());
        for arg in args {
            command += &format!(" {}", shell_quote(arg));
        }
        let done = self.ssh(&command, stdin)?;
        let (host, version) = (self.host, env!("CARGO_PKG_VERSION"));
        if done.status.code() == Some(NOT_FOUND) {
            bail!(
                "cargo-speedup is not installed on {host}. To install it:\n  {}",
                self.install_speedup()
            );
        }
        if !done.status.success() {
            bail!(
                "cargo-speedup failed on {host}. If it is not version {version}, install that:\n  {}",
                self.install_speedup()
            );
        }
        let printed = String::from_utf8(done.stdout)?;
        let answer = printed.lines().last().unwrap_or_default();
        serde_json::from_str(answer).with_context(|| format!("odd answer from {host}: {answer}"))
    }

    /// The start of a command there that needs Rust.
    fn env(&self) -> String {
        let mut env = format!("{WITH_RUST} RUSTUP_AUTO_INSTALL=0");
        if let Some(toolchain) = &self.toolchain {
            env += &format!(" RUSTUP_TOOLCHAIN={}", shell_quote(toolchain));
        }
        env
    }

    /// Runs `cargo speedup` with these arguments there, for the user: input and
    /// output are ours. Returns its exit code.
    fn run_cargo(&self, args: &[String]) -> Result<i32> {
        let source = shell_quote(&format!("{}/src/{}", self.dir, self.cwd));
        // Outside the source, and apart from the builds for other machines.
        // Absolute, as Cargo would read it from the folder it runs in.
        let target_dir = shell_quote(&format!("{}/target-there", self.dir));
        let target_dir = format!(r#""$HOME"/{target_dir}"#);
        // The empty host keeps the command from being sent on again.
        let mut command = format!(
            "cd {source} && exec {} {HOST}= CARGO_TARGET_DIR={target_dir} \
             CARGO_BUILD_BUILD_DIR={target_dir} cargo-speedup speedup",
            self.env()
        );
        for arg in args {
            command += &format!(" {}", shell_quote(arg));
        }
        let mut ssh = Command::new("ssh");
        ssh.args(SSH_OPTIONS);
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            // A terminal there, so that Ctrl-C and prompts work. Not with output
            // elsewhere: a terminal mixes stderr into it. The log level hides
            // the note that ssh prints when it closes.
            ssh.args(["-t", "-o", "LogLevel=ERROR"]);
        }
        let status = ssh.args([self.host, &command]).status().context("ssh")?;
        let code = status.code();
        // `ssh` also returns this when a signal, like the one of Ctrl-C, ends
        // the command there. The steps before have reached the machine.
        if code == Some(SSH_FAILED) {
            eprintln!(
                "cargo-speedup: the program on {} was stopped or exited with {SSH_FAILED}, \
                 or the SSH connection was lost",
                self.host
            );
        }
        Ok(code.unwrap_or(1))
    }

    /// Runs a command there. Quote what comes from the user with `shell_quote`.
    fn ssh(&self, command: &str, stdin: Stdio) -> Result<Output> {
        let done = Command::new("ssh")
            .args(SSH_OPTIONS)
            .args([self.host, command])
            .stdin(stdin)
            .stderr(Stdio::inherit())
            .output()
            .context("ssh")?;
        if done.status.code() == Some(SSH_FAILED) {
            bail!("the SSH connection to {} failed", self.host);
        }
        Ok(done)
    }

    fn rsync(&self) -> Command {
        let mut rsync = Command::new("rsync");
        rsync
            .arg("-e")
            .arg(format!("ssh {}", SSH_OPTIONS.join(" ")));
        rsync
    }

    /// Gets the recorded links and their inputs.
    fn fetch_capture(&self, to: &Path) -> Result<()> {
        // rsync compares size and time, and a new record may have both of the
        // old one. An input has its content in its name.
        let links = to.join("links");
        if links.exists() {
            fs::remove_dir_all(links)?;
        }
        let mut rsync = self.rsync();
        rsync
            .args(["-rlptz", "--delete"])
            .arg(format!("{}:{}/capture/", self.host, self.dir))
            .arg(to);
        self.run_rsync(rsync)
    }

    /// Gets a finished file; `file` is relative to the project folder.
    fn fetch(&self, file: &str, to: &Path) -> Result<()> {
        // Old versions of rsync give the path to the shell there as it is, new
        // ones quote it: only a plain one means the same to both.
        let is_plain = |c: char| c.is_alphanumeric() || "/._-+".contains(c);
        if !file.chars().all(is_plain) {
            bail!("cannot copy `{file}`: use a name without special characters");
        }
        let mut rsync = self.rsync();
        rsync
            .args(["-rlptz", "--checksum"])
            .arg(format!("{}:{}/{file}", self.host, self.dir))
            .arg(to);
        self.run_rsync(rsync)
    }

    fn run_rsync(&self, mut rsync: Command) -> Result<()> {
        // openrsync may talk on stdout, which belongs to the user's program.
        let done = rsync.stdin(Stdio::null()).stderr(Stdio::inherit()).output();
        let done = match done {
            Err(e) if e.kind() == ErrorKind::NotFound => bail!(
                "rsync is not installed on this machine. \
                 To install it on Debian or Ubuntu, for example:\n  sudo apt install rsync"
            ),
            done => done.context("rsync")?,
        };
        if done.status.code() == Some(NOT_FOUND) {
            bail!(
                "rsync is not installed on {0}. To install it on Debian or Ubuntu, for example:\n  \
                 ssh -t {0} sudo apt install rsync",
                self.host
            );
        }
        if !done.status.success() {
            bail!("rsync failed ({})", done.status);
        }
        Ok(())
    }
}

/// Puts what was built into the target folder. Stops at the first link that fails.
// shortcut: links again when nothing changed; compare the record with the last
// one if that ever takes long.
fn finish(server: &Server, target_dir: &Path, local_dir: &Path, made: &[Json]) -> Result<Linked> {
    let capture = local_dir.join("capture");
    if made.iter().any(|product| product["capture"].is_string()) {
        server.fetch_capture(&capture)?;
    }
    for product in made {
        let file = product["file"].as_str().context("a file without a name")?;
        if file.ends_with(".rlib") {
            continue; // of use only to Cargo
        }
        let out = local_path(target_dir, product)?;
        fs::create_dir_all(out.parent().context("odd file name")?)?;
        let linked = match product["capture"].as_str() {
            Some(id) => capture::replay(&capture, id, &out)?,
            None => {
                server.fetch(file, &out)?;
                Linked::Done
            }
        };
        match linked {
            Linked::Done => eprintln!("cargo-speedup: built {}", out.display()),
            failed => return Ok(failed),
        }
    }
    Ok(Linked::Done)
}

/// Where `finish` puts a product.
fn local_path(target_dir: &Path, product: &Json) -> Result<PathBuf> {
    let file = product["file"].as_str().context("a file without a name")?;
    let inside = file.strip_prefix("target/").context("odd file name")?;
    Ok(target_dir.join(inside))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(args: &str, env_host: Option<&str>) -> Result<(Option<Remote>, String)> {
        let args: Vec<_> = args.split(' ').map(String::from).collect();
        let (remote, rest) = take_options(&args, env_host.map(String::from))?;
        Ok((remote, rest.join(" ")))
    }

    #[test]
    fn options_are_only_taken_before_the_separator() {
        let (remote, rest) = take("build --remote a -p x --link=here -- --link", None).unwrap();
        let remote = remote.unwrap();
        assert_eq!(remote.host, "a");
        assert_eq!(remote.link_at, Some(LinkAt::Here));
        assert!(!remote.run_there);
        assert_eq!(rest, "build -p x -- --link");

        let after = "run -- --remote a --run-there";
        let (remote, rest) = take(after, None).unwrap();
        assert!(remote.is_none());
        assert_eq!(rest, after);
    }

    #[test]
    fn options_after_the_first_argument_of_a_program_are_its_own() {
        for local in [
            "run foo --link x",
            "run foo --remote y --run-there",
            "run - --remote y",
            "run -p app -qF x --bin=a foo --link x",
        ] {
            let (remote, rest) = take(local, None).unwrap();
            assert!(remote.is_none(), "{local}");
            assert_eq!(rest, local);
        }
        let (remote, rest) = take("run -p app --remote a foo --remote b", None).unwrap();
        assert_eq!(remote.unwrap().host, "a");
        assert_eq!(rest, "run -p app foo --remote b");
        // Cargo reads options after the name of a test.
        let (remote, rest) = take("test name --remote a", None).unwrap();
        assert_eq!(remote.unwrap().host, "a");
        assert_eq!(rest, "test name");
    }

    #[test]
    fn the_variable_is_the_default_host() {
        let host = |args: &str, env: &str| {
            let (remote, _) = take(args, Some(env)).unwrap();
            remote.map(|r| r.host)
        };
        assert_eq!(host("build", "a"), Some("a".into()));
        assert_eq!(host("build --remote b", "a"), Some("b".into()));
        assert_eq!(host("build --remote=", "a"), None);
        assert_eq!(host("build", ""), None);
        for args in [
            "build --link here",
            "run --run-there",
            "build --remote= --link here",
        ] {
            assert!(take(args, None).is_err(), "{args}");
        }
        assert!(take("build --remote", None).is_err());
        assert!(take("build --remote a --link nowhere", None).is_err());
    }

    #[test]
    fn rejects_a_host_that_ssh_would_read_as_an_option() {
        for host in ["-oProxyCommand=x", "a b", "a\tb", "a\nb"] {
            let joined = [format!("--remote={host}")];
            assert!(take_options(&joined, None).is_err(), "{host:?}");
            let apart = ["--remote".to_string(), host.to_string()];
            assert!(take_options(&apart, None).is_err(), "{host:?}");
            assert!(take_options(&[], Some(host.into())).is_err(), "{host:?}");
        }
    }

    fn command_line(args: &str) -> CommandLine {
        let args: Vec<_> = args.split(' ').map(String::from).collect();
        CommandLine::parse(&args).unwrap()
    }

    #[test]
    fn test_programs_get_the_name_of_a_test_and_what_follows_the_separator() {
        let for_programs = |args: &str| command_line(args).program_args.join(" ");
        for option in WITH_VALUE {
            let args = format!("test {option} value name --no-fail-fast -- --nocapture x");
            assert_eq!(for_programs(&args), "name --nocapture x", "{args}");
        }
        for args in [
            "test name",
            "test --no-run name",
            "test -q name",
            "test -p=app name",
            "test -papp name",
            "test -qp app name",
            "test -vj4 name",
            "test -j -1 name",
            "test --test=a name",
            "test --timings --workspace name -p app",
        ] {
            assert_eq!(for_programs(args), "name", "{args}");
        }
        assert_eq!(for_programs("test -p app"), "");
        assert_eq!(for_programs("test -- -- a"), "-- a");
        let args = "test -p app name -- x";
        assert_eq!(command_line(args).args_there.join(" "), args);
    }

    #[test]
    fn run_leaves_the_arguments_of_the_program_to_it() {
        for (args, there, for_program) in [
            ("run -p app -- a -- b", "build -p app", "a -- b"),
            (
                "run -p app a --release -- b",
                "build -p app",
                "a --release -- b",
            ),
            ("run --bin a -qF x", "build --bin a -qF x", ""),
            ("run -q - -r", "build -q", "- -r"),
        ] {
            let line = command_line(args);
            assert_eq!(line.args_there.join(" "), there);
            assert_eq!(line.program_args.join(" "), for_program);
            assert!(!line.has("--release"));
        }
        assert!(command_line("run -qr").has("-r"));
    }

    #[test]
    fn settings_that_are_not_sent_are_named() {
        let set = [
            "PATH",
            "RUSTFLAGS",
            "CARGO_PROFILE_DEV_DEBUG",
            "CARGO_HOME",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_TARGET_DIR",
            "CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS",
            "CARGO_BUILD_TARGET",
            "CARGO_BUILD_RUSTFLAGS",
            "CARGO_BUILD_JOBS",
        ];
        assert_eq!(
            unsent_variables(set.map(OsString::from).into_iter()),
            [
                "CARGO_BUILD_RUSTFLAGS",
                "CARGO_BUILD_TARGET",
                "CARGO_ENCODED_RUSTFLAGS",
                "CARGO_PROFILE_DEV_DEBUG",
                "CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS",
                "RUSTFLAGS"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn files_are_listed_as_they_are_on_disk() {
        let root = std::env::temp_dir().join(format!("speedup-walk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |file: &str| {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        };
        let git = |args: &[&str]| {
            output(Command::new("git").current_dir(&root).args(args)).unwrap();
        };
        for file in ["a/gen.rs", "a/absent.rs", "a/late.log", "real/x", "out/x"] {
            write(file);
        }
        git(&["init", "-q"]);
        git(&["add", "a", "real"]);
        fs::write(root.join(".gitignore"), "*.log\n/private/\n").unwrap();
        for file in ["private/key", "real/some.log", "new"] {
            write(file);
        }
        fs::rename(root.join("a/gen.rs"), root.join("a/Gen.rs")).unwrap();
        // Not on disk, though Git still expects it.
        git(&["update-index", "--skip-worktree", "a/absent.rs"]);
        fs::remove_file(root.join("a/absent.rs")).unwrap();
        std::os::unix::fs::symlink("real", root.join("link")).unwrap();

        let checkout = Checkout {
            root: canonical(&root).unwrap(),
            cwd: String::new(),
            target_dir: root.join("out"),
            metadata: Json::Null,
            state_dir: PathBuf::new(),
            ignores_lock_file: false,
        };
        let excluded = Excluded::find(&checkout).unwrap();
        let files = files_below(&checkout.root, &excluded).unwrap();
        let files: Vec<_> = files.iter().map(|f| String::from_utf8_lossy(f)).collect();
        // Git does not ignore a file that it tracks, like `a/late.log`.
        let expected = [
            ".gitignore",
            "a/Gen.rs",
            "a/late.log",
            "link",
            "new",
            "real/x",
        ];
        assert_eq!(files, expected);
        assert!(excluded.contains(b"any/.git", true));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exclude_patterns_match_only_their_path() {
        let pattern = |path: &str| String::from_utf8(exclude_pattern(path.as_bytes())).unwrap();
        assert_eq!(pattern("a b/.env"), "/a b/.env\0");
        assert_eq!(pattern(r"a\b"), "/a\\b\0");
        assert_eq!(pattern(r"a\b*?[c]"), "/a\\\\b\\*\\?\\[c]\0");
        assert_eq!(pattern("a\n[\r"), "/a\n\\[\r\0");
        assert_eq!(pattern("a\\\r"), "/a\\\r\0");
    }
}
