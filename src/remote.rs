//! The client of a remote build: another machine compiles, this one links.
//! The other machine's side is in `serve`.

use crate::capture::{self, Linked};
use crate::cli::LinkAt;
use crate::project::{canonical, cargo, output, path_from, stdout};
use anyhow::{Context, Result, bail};
use serde_json::Value as Json;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::ErrorKind;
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

/// Cargo options that would change what is built, or where to.
const UNSUPPORTED: [&str; 7] = [
    "--release",
    "-r",
    "--profile",
    "--target",
    "--target-dir",
    "--manifest-path",
    "--message-format",
];

/// `ssh` exits with this when it, and not the command, failed.
const SSH_FAILED: i32 = 255;
/// A shell exits with this when there is no such program, and rsync passes it on.
const NOT_FOUND: i32 = 127;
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
    let mut rest = Vec::new();
    let mut args = args.iter().cloned();
    while let Some(arg) = args.next() {
        if arg == "--" {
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

/// Builds on the remote machine and returns the exit code for the user.
/// `args` starts with the Cargo command.
pub fn run(remote: &Remote, args: &[String]) -> Result<i32> {
    refuse_unsupported(remote, args)?;
    let checkout = Checkout::find()?;
    let rust = Rust::find()?;
    warn_about_unsent_settings(&checkout);

    let local_dir = checkout.target_dir.join("cargo-speedup-remote");
    create_target_dir(&checkout.target_dir)?;
    fs::create_dir_all(&local_dir)?;
    fs::create_dir_all(&checkout.state_dir)?;
    // The first is for the folder on the server, which workspaces of one
    // checkout share. The second is for the target folder, which checkouts may
    // share. Always in this order, or two builds could wait for each other.
    let _checkout_lock = lock(&checkout.state_dir.join("lock"))?;
    let _target_lock = lock(&local_dir.join("lock"))?;

    let mut server = Server {
        host: &remote.host,
        dir: checkout.dir_on_server(),
        cwd: &checkout.cwd,
        toolchain: None,
        thaw: false,
    };
    server.send(&checkout, &local_dir.join("exclude"))?;
    let has_same_platform = server.prepare(&rust)?;
    let link_at = match remote.link_at {
        Some(LinkAt::There) if !has_same_platform => {
            bail!("--link there is not supported yet when the two machines differ")
        }
        Some(wanted) => wanted,
        None if has_same_platform => LinkAt::There,
        None => LinkAt::Here,
    };
    loop {
        let answer = server.build(&rust.host, link_at, args)?;
        let code = answer["code"].as_i64().context("no exit code")?;
        if code != 0 {
            return Ok(i32::try_from(code)?);
        }
        let made = answer["made"].as_array().context("no list of files")?;
        match finish(&server, &checkout.target_dir, &local_dir, made)? {
            Linked::Done => return Ok(0),
            // As in a local build: the metadata that was kept there may promise
            // an instance of a generic function that is gone now.
            Linked::UndefinedSymbols(_) if !server.thaw => {
                eprintln!("cargo-speedup: a full rebuild is needed after all; retrying");
                server.thaw = true;
            }
            Linked::UndefinedSymbols(output) => {
                eprint!("{output}");
                return Ok(1);
            }
            Linked::Failed { code, output } => {
                eprint!("{output}");
                return Ok(code);
            }
        }
    }
}

fn refuse_unsupported(remote: &Remote, args: &[String]) -> Result<()> {
    if cfg!(windows) {
        bail!("remote builds are not supported on Windows");
    }
    if remote.run_there {
        bail!("--run-there is not supported yet");
    }
    let command = args.first().context("no Cargo command")?;
    if command == "run" || command == "test" {
        bail!("`{command}` is not supported yet on a remote machine; use `--remote=` to stay here");
    }
    for arg in args.iter().take_while(|a| *a != "--") {
        let name = arg.split('=').next().unwrap_or(arg);
        if UNSUPPORTED.contains(&name) {
            bail!(
                "`{name}` is not supported in a remote build, which makes the dev profile \
                 for this machine; use `--remote=` to build here"
            );
        }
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
        name == "RUSTFLAGS"
            || name == "CARGO_ENCODED_RUSTFLAGS"
            || name.starts_with("CARGO_PROFILE_")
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
        })
    }

    /// Relative to the home folder, which is where SSH starts.
    fn dir_on_server(&self) -> String {
        let hash = short_hash(self.root.as_os_str().as_encoded_bytes());
        format!(".cache/cargo-speedup/{hash}")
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
        let mut patterns = b".git\n".to_vec();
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
            "remote builds do not support a Git repository inside another one: {}",
            String::from_utf8_lossy(inner)
        );
    }
    Ok(())
}

/// One line of an rsync exclude list that matches just this path.
fn exclude_pattern(path: &[u8]) -> Vec<u8> {
    let is_wildcard = |byte: &u8| b"*?[\n\r".contains(byte);
    // rsync only reads a backslash as an escape next to a wildcard.
    let needs_escapes = path.iter().any(is_wildcard);
    let mut pattern = b"/".to_vec();
    for byte in path {
        match byte {
            // The list has no way to write these; `?` matches any character.
            b'\n' | b'\r' => pattern.push(b'?'),
            b'*' | b'?' | b'[' | b'\\' if needs_escapes => pattern.extend([b'\\', *byte]),
            _ => pattern.push(*byte),
        }
    }
    pattern.push(b'\n');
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

/// Waits until no other remote build holds this file.
fn lock(file: &Path) -> Result<File> {
    let lock = File::create(file).with_context(|| file.display().to_string())?;
    if lock.try_lock().is_err() {
        eprintln!("cargo-speedup: waiting for another remote build");
        lock.lock().with_context(|| file.display().to_string())?;
    }
    Ok(lock)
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
    fn send(&self, checkout: &Checkout, exclude_list: &Path) -> Result<()> {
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

        fs::write(exclude_list, excluded.patterns())?;
        let mut from = checkout.root.clone().into_os_string();
        from.push("/");
        let mut rsync = self.rsync();
        // Without `-t`: Cargo there compares times with those of its last
        // build, so a file that changed must be new by that machine's clock.
        // With `--force`, a folder that is in the way of a file goes, even with
        // files in it that a build script wrote there.
        rsync
            .args(["-rlpz", "--checksum", "--force"])
            .args(["--exclude", "/.git", "--exclude-from"])
            .arg(exclude_list)
            .arg(from)
            .arg(format!("{}:{source}/", self.host));
        if is_first {
            // Nothing is known yet about what is there. Later this would also
            // delete what build scripts write into the source.
            rsync.arg("--delete");
        }
        self.run_rsync(rsync)?;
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

    /// Finds a Rust there that is the same as ours, and says if the machine
    /// has our platform too.
    fn prepare(&mut self, rust: &Rust) -> Result<bool> {
        let host = self.host;
        let (release, target) = (&rust.release, &rust.host);
        let mut found = self.check(target)?;
        if !rust.is_same_as(&found) {
            self.toolchain = Some(release.clone());
            found = self.check(target)?;
        }
        let install =
            format!("ssh {host} rustup toolchain install {release} --profile minimal -t {target}");
        if !rust.is_same_as(&found) {
            bail!("{host} does not have the same Rust, {release}. To install it:\n  {install}");
        }
        if found["has_target"] != true {
            let add = format!(
                "cd {} && rustup target add {target}",
                shell_quote(&format!("{}/src/{}", self.dir, self.cwd))
            );
            let fix = match self.toolchain {
                Some(_) => install,
                None => format!("ssh {host} {}", shell_quote(&add)),
            };
            bail!("{host} cannot build for {target} yet. To install what is missing:\n  {fix}");
        }
        if found["has_cc"] != true {
            bail!(
                "{host} has no C compiler: build scripts and proc macros need `cc` there. \
                 To install it on Debian or Ubuntu, for example:\n  \
                 ssh -t {host} sudo apt install build-essential"
            );
        }
        Ok(found["host"] == target.as_str())
    }

    fn check(&self, target: &str) -> Result<Json> {
        let command = [
            "remote-check",
            "--dir",
            &self.dir,
            "--cwd",
            self.cwd,
            target,
        ];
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
        format!(
            "ssh {} cargo install --locked --git {} --tag v{}",
            self.host,
            env!("CARGO_PKG_REPOSITORY"),
            env!("CARGO_PKG_VERSION")
        )
    }

    /// Runs `cargo-speedup` there and reads the last line that it prints.
    fn speedup(&self, args: &[&str], stdin: Stdio) -> Result<Json> {
        // `env`, as not every login shell knows `NAME=value command`.
        let mut command = r#"env PATH="$HOME/.cargo/bin:$PATH" RUSTUP_AUTO_INSTALL=0"#.to_string();
        if let Some(toolchain) = &self.toolchain {
            command += &format!(" RUSTUP_TOOLCHAIN={}", shell_quote(toolchain));
        }
        command += " cargo-speedup";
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
        let inside = file.strip_prefix("target/").context("odd file name")?;
        let out = target_dir.join(inside);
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

/// Makes one word of `arg` for the shell of the build machine.
fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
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

    #[test]
    fn quotes_arguments_for_the_remote_shell() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("$(x)"), "'$(x)'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn settings_that_are_not_sent_are_named() {
        let set = [
            "PATH",
            "RUSTFLAGS",
            "CARGO_PROFILE_DEV_DEBUG",
            "CARGO_HOME",
            "CARGO_ENCODED_RUSTFLAGS",
        ];
        assert_eq!(
            unsent_variables(set.map(OsString::from).into_iter()),
            [
                "CARGO_ENCODED_RUSTFLAGS",
                "CARGO_PROFILE_DEV_DEBUG",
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
        assert_eq!(pattern("a b/.env"), "/a b/.env\n");
        assert_eq!(pattern(r"a\b"), "/a\\b\n");
        assert_eq!(pattern(r"a\b*?[c]"), "/a\\\\b\\*\\?\\[c]\n");
        assert_eq!(pattern("a\n[\r"), "/a?\\[?\n");
    }
}
