use anyhow::{Context, Result, bail};
use std::path::PathBuf;

pub const HELP: &str = "\
Usage: cargo speedup <build|check|run|test> [--explain] [CARGO ARGS]

Like the Cargo command, but does not recompile the crates above an edited one
when the edit cannot affect them. With --explain, shows what was compiled, what
was skipped, and why.

Another machine can compile; this one links, and runs programs and tests:
      --remote <HOST>            SSH name of the machine; `--remote=` for none
                                 [default: $CARGO_SPEEDUP_REMOTE]
      --link <here|there>        Where to link [default: there if both machines
                                 have the same platform, else here]
      --run-there                With `run` and `test`: run on the build machine

Usage: cargo speedup [OPTIONS] [-- <CARGO ARGS>]
       cargo speedup apply        Write the last result to your project

Tries compile-time settings on your own project, measures each one, and keeps
only those that help. Measuring happens in a copy; your files are not touched
until you apply the result.

Options:
      --mode <build|check|test>  Command to speed up [default: build]
      --optimize <edit|cold>     Rebuild after an edit, or build from scratch [default: edit]
      --edit <FILE>              File to edit [default: the one git says you change most]
      --runs <N>                 Timed rebuilds per setting [default: 5]
      --only <ID,...>            Try only these settings
      --min-gain <PERCENT>       Ignore smaller gains [default: 5]
      --apply                    Write the result without a separate `apply`
      --json                     Print the result as JSON
  -h, --help                     Print help
  -V, --version                  Print version

Cargo args are passed to every build, e.g. `cargo speedup -- -p app --all-features`.
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Build,
    Check,
    Test,
}

impl Mode {
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Mode::Build => &["build"],
            Mode::Check => &["check"],
            Mode::Test => &["test", "--no-run"],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    Edit,
    Cold,
}

#[derive(Debug)]
pub struct Opts {
    pub mode: Mode,
    pub goal: Goal,
    pub edit: Option<PathBuf>,
    pub runs: usize,
    pub only: Vec<String>,
    pub min_gain: f64,
    pub apply: bool,
    pub json: bool,
    pub cargo_args: Vec<String>,
}

#[derive(Debug)]
pub enum Action {
    Run(Opts),
    Apply,
    /// `build`, `check`, `run` or `test`, with its arguments.
    Build(Vec<String>),
    Print(String),
    // Run by the client of a remote build, not by people: not in the help.
    RemoteCheck(RemoteCheck),
    RemoteBuild(RemoteBuild),
    /// Reads the names of the files on stdin.
    RemoteForget {
        dir: PathBuf,
    },
}

/// Where the programs of a remote build are linked, as the client sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkAt {
    /// On the client; the build machine only records the link.
    Here,
    /// On the build machine.
    There,
}

impl LinkAt {
    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "here" => LinkAt::Here,
            "there" => LinkAt::There,
            v => bail!("cannot link `{v}`: use here or there"),
        })
    }
}

#[derive(Debug)]
pub struct RemoteCheck {
    /// The project folder, with the source in `src`.
    pub dir: PathBuf,
    /// Where the client runs the command, relative to `src`.
    pub cwd: PathBuf,
    pub target: String,
    /// Also look for what links macOS programs on another platform.
    pub zig: bool,
}

#[derive(Debug)]
pub struct RemoteBuild {
    /// The project folder, with the source in `src`.
    pub dir: PathBuf,
    /// Where the client runs the command, relative to `src`.
    pub cwd: PathBuf,
    pub target: String,
    pub link_at: LinkAt,
    /// First forget the metadata that was kept from earlier builds.
    pub thaw: bool,
    /// `build`, `check` or `test`.
    pub command: String,
    pub args: Vec<String>,
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Action> {
    let mut args = args.into_iter().peekable();
    // `cargo speedup` runs `cargo-speedup speedup ...`.
    args.next_if(|a| a == "speedup");
    let mut o = Opts {
        mode: Mode::Build,
        goal: Goal::Edit,
        edit: None,
        runs: 5,
        only: vec![],
        min_gain: 5.0,
        apply: false,
        json: false,
        cargo_args: vec![],
    };
    if args
        .peek()
        .is_some_and(|a| ["build", "check", "run", "test"].contains(&a.as_str()))
    {
        return Ok(Action::Build(args.collect()));
    }
    if args.next_if(|a| a == "apply").is_some() {
        if let Some(extra) = args.next() {
            bail!("`apply` takes no arguments, found `{extra}`");
        }
        return Ok(Action::Apply);
    }
    if args.next_if(|a| a == "remote-check").is_some() {
        return remote_check(args);
    }
    if args.next_if(|a| a == "remote-build").is_some() {
        return remote_build(args);
    }
    if args.next_if(|a| a == "remote-forget").is_some() {
        let dir = args.next_if(|a| a == "--dir").and_then(|_| args.next());
        return Ok(Action::RemoteForget {
            dir: dir.context("`remote-forget` needs --dir")?.into(),
        });
    }
    while let Some(arg) = args.next() {
        let (name, mut inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (arg, None),
        };
        let mut value = || {
            inline
                .take()
                .or_else(|| args.next())
                .with_context(|| format!("{name} needs a value"))
        };
        match name.as_str() {
            "--mode" => {
                o.mode = match value()?.as_str() {
                    "build" => Mode::Build,
                    "check" => Mode::Check,
                    "test" => Mode::Test,
                    v => bail!("unknown mode `{v}`: use build, check or test"),
                }
            }
            "--optimize" => {
                o.goal = match value()?.as_str() {
                    "edit" => Goal::Edit,
                    "cold" => Goal::Cold,
                    v => bail!("cannot optimize `{v}`: use edit or cold"),
                }
            }
            "--edit" => o.edit = Some(value()?.into()),
            "--runs" => {
                o.runs = value()?.parse().context("--runs needs a number")?;
                if o.runs < 3 {
                    bail!("--runs must be at least 3 to tell gains from noise");
                }
            }
            "--only" => o.only = value()?.split(',').map(|s| s.trim().to_string()).collect(),
            "--min-gain" => {
                o.min_gain = value()?.parse().context("--min-gain needs a number")?;
                if !(0.0..100.0).contains(&o.min_gain) {
                    bail!("--min-gain must be between 0 and 100");
                }
            }
            "--apply" => o.apply = true,
            "--json" => o.json = true,
            "-h" | "--help" => return Ok(Action::Print(HELP.into())),
            "-V" | "--version" => {
                return Ok(Action::Print(format!(
                    "cargo-speedup {}\n",
                    env!("CARGO_PKG_VERSION")
                )));
            }
            "--" => {
                o.cargo_args = args.by_ref().collect();
                break;
            }
            other => bail!("unknown option `{other}`; see `cargo speedup --help`"),
        }
        if inline.is_some() {
            bail!("{name} does not take a value");
        }
    }
    for a in &o.cargo_args {
        let name = a.split('=').next().unwrap_or(a);
        if [
            "--release",
            "-r",
            "--profile",
            "--target",
            "--target-dir",
            "--manifest-path",
        ]
        .contains(&name)
        {
            bail!("`{name}` is not supported: only the dev profile of the host target is tuned");
        }
    }
    Ok(Action::Run(o))
}

fn remote_check(mut args: impl Iterator<Item = String>) -> Result<Action> {
    let (mut dir, mut cwd, mut target, mut zig) = (None, PathBuf::new(), None, false);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--dir" => dir = Some(value()?.into()),
            "--cwd" => cwd = value()?.into(),
            "--zig" => zig = true,
            other if other.starts_with('-') || target.is_some() => {
                bail!("unknown option `{other}` for `remote-check`")
            }
            _ => target = Some(arg),
        }
    }
    Ok(Action::RemoteCheck(RemoteCheck {
        dir: dir.context("`remote-check` needs --dir")?,
        cwd,
        target: target.context("`remote-check` needs a target")?,
        zig,
    }))
}

fn remote_build(mut args: impl Iterator<Item = String>) -> Result<Action> {
    let (mut dir, mut target, mut link_at, mut thaw) = (None, None, None, false);
    let mut cwd = PathBuf::new();
    while let Some(arg) = args.next().filter(|a| a != "--") {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--dir" => dir = Some(value()?.into()),
            "--cwd" => cwd = value()?.into(),
            "--target" => target = Some(value()?),
            "--link" => link_at = Some(LinkAt::parse(&value()?)?),
            "--thaw" => thaw = true,
            other => bail!("unknown option `{other}` for `remote-build`"),
        }
    }
    let command = args
        .next()
        .filter(|c| ["build", "check", "test"].contains(&c.as_str()))
        .context("`remote-build` needs build, check or test after `--`")?;
    Ok(Action::RemoteBuild(RemoteBuild {
        dir: dir.context("`remote-build` needs --dir")?,
        cwd,
        target: target.context("`remote-build` needs --target")?,
        link_at: link_at.context("`remote-build` needs --link")?,
        thaw,
        command,
        args: args.collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &str) -> Result<Action> {
        parse(args.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_both_value_forms_and_passthrough() {
        let Action::Run(o) = run("speedup --mode=check --runs 7 --only a,b -- -p app").unwrap()
        else {
            panic!()
        };
        assert_eq!((o.mode, o.runs), (Mode::Check, 7));
        assert_eq!(o.only, ["a", "b"]);
        assert_eq!(o.cargo_args, ["-p", "app"]);
    }

    #[test]
    fn prints_its_version_with_and_without_cargo() {
        for args in ["--version", "speedup --version"] {
            let Action::Print(text) = run(args).unwrap() else {
                panic!("{args}")
            };
            assert_eq!(
                text,
                concat!("cargo-speedup ", env!("CARGO_PKG_VERSION"), "\n")
            );
        }
    }

    #[test]
    fn rejects_bad_input() {
        for bad in [
            "--runs 1",
            "--mode x",
            "--runs",
            "--json=1",
            "--nope",
            "apply x",
            "-- --release",
            "remote-check x",
            "remote-forget d",
            "remote-check --dir d",
            "remote-check --dir d t u",
            "remote-build --dir d --target t --link here",
            "remote-build --dir d --target t --link here -- run",
            "remote-build --dir d --target t -- build",
        ] {
            assert!(run(bad).is_err(), "{bad}");
        }
    }
}
