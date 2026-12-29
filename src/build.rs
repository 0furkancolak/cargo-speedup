//! `cargo speedup build` and friends: Cargo with our rustc wrapper.

use crate::command_line::{asks_for_help, take_options};
use crate::project::cargo;
use crate::remote;
use crate::wrapper::LOG;
use anyhow::{Result, bail};
use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::process::{Command, ExitStatus, Stdio};

pub fn run(args: &[String]) -> Result<i32> {
    let (remote, args) = take_options(args, std::env::var(remote::HOST).ok())?;
    if let Some(remote) = remote
        && !asks_for_help(&args)?
    {
        return remote::run(&remote, &args);
    }
    run_cargo(&args, |cargo| Ok(cargo.status()?))
}

/// Like `run`, but with more variables, and returns Cargo's stdout.
pub fn run_with(args: &[String], env: &[(String, OsString)]) -> Result<(i32, String)> {
    let mut stdout = String::new();
    let code = run_cargo(args, |cargo| {
        let vars = env.iter().map(|(name, value)| (name, value));
        let out = cargo.envs(vars).stderr(Stdio::inherit()).output()?;
        stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        Ok(out.status)
    })?;
    Ok((code, stdout))
}

/// `start` runs the prepared command. `run` must leave stdin and stdout alone,
/// as `cargo run` hands them to the user's program.
fn run_cargo(
    args: &[String],
    mut start: impl FnMut(&mut Command) -> Result<ExitStatus>,
) -> Result<i32> {
    for var in [
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ] {
        if std::env::var_os(var).is_some_and(|v| !v.is_empty()) {
            bail!("{var} is already set; only one workspace wrapper can be used");
        }
    }
    let (explain, args) = take_explain(args);
    let log = std::env::temp_dir().join(format!("cargo-speedup-{}.log", std::process::id()));
    let mut code = 1;
    for attempt in 0..2 {
        let _ = fs::remove_file(&log);
        let mut cargo = cargo();
        cargo
            .args(&args)
            .env("RUSTC_WORKSPACE_WRAPPER", std::env::current_exe()?)
            .env(LOG, &log);
        let status = start(&mut cargo)?;
        code = status.code().unwrap_or(1);
        let text = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        if code != 0 && attempt == 0 && text.lines().any(|l| l == "retry") {
            eprintln!("cargo-speedup: a full rebuild is needed after all; retrying");
            continue;
        }
        eprint!("{}", report(&text, explain));
        break;
    }
    Ok(code)
}

/// `--explain` is ours, unless it comes after `--`.
fn take_explain(args: &[String]) -> (bool, Vec<String>) {
    let ours = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let mut rest = args.to_vec();
    match args[..ours].iter().position(|a| a == "--explain") {
        Some(i) => {
            rest.remove(i);
            (true, rest)
        }
        None => (false, rest),
    }
}

fn report(log: &str, explain: bool) -> String {
    let entries: Vec<[&str; 4]> = log
        .lines()
        .filter_map(|l| {
            let mut parts = l.splitn(4, '\t');
            Some([parts.next()?, parts.next()?, parts.next()?, parts.next()?])
        })
        .collect();
    let seconds = |ms: &str| ms.parse::<f64>().unwrap_or(0.0) / 1000.0;
    let mut out = String::new();
    if explain {
        for [what, name, ms, why] in entries.iter().filter(|e| e[0] != "reused") {
            let what = if *what == "linked" {
                "built"
            } else {
                "compiled"
            };
            let _ = writeln!(out, "  {what:<9}{name:<24}{:>6.1}s  {why}", seconds(ms));
        }
    }
    let skipped: Vec<_> = entries.iter().filter(|e| e[0] == "reused").collect();
    if skipped.is_empty() {
        return out;
    }
    if explain {
        for [_, name, ..] in &skipped {
            let _ = writeln!(
                out,
                "  skipped  {name:<24}{:>7}  nothing it uses changed",
                ""
            );
        }
    }
    let (n, s) = (skipped.len(), if skipped.len() == 1 { "" } else { "s" });
    let _ = writeln!(
        out,
        "cargo-speedup: skipped {n} crate{s} that the change cannot affect"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explain_is_only_taken_before_the_separator() {
        let split = |s: &str| {
            let args: Vec<_> = s.split_whitespace().map(String::from).collect();
            let (e, rest) = take_explain(&args);
            (e, rest.join(" "))
        };
        assert_eq!(split("run --explain -p a"), (true, "run -p a".into()));
        assert_eq!(
            split("run -- --explain"),
            (false, "run -- --explain".into())
        );
    }

    #[test]
    fn reports_what_happened() {
        let log = "hidden\tcore\t1200\tprivate\nreused\tmid\t0\t\nlinked\tapp\t300\tx\n";
        let short = report(log, false);
        assert!(short.starts_with("cargo-speedup: skipped 1 crate that"));
        let long = report(log, true);
        assert!(long.contains("core") && long.contains("private") && long.contains("skipped  mid"));
        assert_eq!(report("compiled\ta\t1\tx\n", false), "");
    }
}
