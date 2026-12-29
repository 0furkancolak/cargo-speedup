//! Reads the command line of a remote build: our options and Cargo's.

use crate::cli::LinkAt;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value as Json;
use std::collections::BTreeSet;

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
pub const TEST_TARGETS: [&str; 10] = [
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
pub struct CommandLine {
    /// `build`, `check`, `run` or `test`.
    pub command: String,
    options: Vec<CargoOption>,
    /// The command for the build machine.
    pub args_there: Vec<String>,
    /// What the program or each test program gets.
    pub program_args: Vec<String>,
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
    pub fn parse(args: &[String]) -> Result<Self> {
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

    pub fn has(&self, name: &str) -> bool {
        self.options.iter().any(|o| o.name == name)
    }

    /// Settles which program `run` means, as far as that is clear before the build.
    pub fn choose_program(&mut self, metadata: &Json) -> Result<()> {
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
pub fn refuse_unless_one(programs: &[&Json]) -> Result<()> {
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

pub fn refuse_unsupported(remote: &Remote, line: &CommandLine) -> Result<()> {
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
}
