//! The build machine's side of a remote build. The client runs these commands
//! over SSH and reads the last line of stdout; people read stderr.

use crate::cli::{LinkAt, RemoteBuild, RemoteCheck};
use crate::project::{canonical, lock, path_from, stdout};
use crate::{build, capture, wrapper, zig};
use anyhow::{Context, Result};
use serde_json::{Value as Json, json};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Tells rustup to report a missing toolchain, not to install it.
const NO_INSTALL: (&str, &str) = ("RUSTUP_AUTO_INSTALL", "0");

/// Messages for this program on stdout, errors and warnings for people on stderr.
const MESSAGE_FORMAT: &str = "--message-format=json-render-diagnostics";

/// Reports which Rust the project gets here, and what else is there.
pub fn check(request: &RemoteCheck) -> Result<()> {
    enter_source(&request.dir, &request.cwd)?;
    // Without the project's toolchain, the client asks for another one.
    let version = stdout(rustc().arg("-vV")).unwrap_or_default();
    let field = |name: &str| version.lines().find_map(|l| l.strip_prefix(name));
    let target = &request.target;
    let target_libs = stdout(rustc().args(["--print", "target-libdir", "--target", target]));
    let cc = Command::new("cc").arg("--version").output();
    let mut answer = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "host": field("host: "),
        "release": field("release: "),
        "commit": field("commit-hash: "),
        "has_target": target_libs.is_ok_and(|d| Path::new(d.trim()).is_dir()),
        "has_cc": cc.is_ok_and(|c| c.status.success()),
    });
    if request.zig {
        answer["has_zig"] = zig::is_installed().into();
    }
    println!("{answer}");
    Ok(())
}

/// Builds the project and reports Cargo's exit code and what was made.
pub fn build(request: &RemoteBuild) -> Result<()> {
    let dir = enter_source(&request.dir, &request.cwd)?;
    // The client has a lock too, but a build here can outlive its client.
    let _lock = lock(&dir.join("lock"))?;
    let target_dir = dir.join("target");
    let capture_dir = dir.join("capture");
    let (name, value) = NO_INSTALL;
    let mut env = vec![
        (name.to_string(), value.into()),
        ("CARGO_TARGET_DIR".to_string(), target_dir.clone().into()),
        // A project may set this one apart, but links are only captured, and
        // state is only found, in the target folder.
        (
            "CARGO_BUILD_BUILD_DIR".to_string(),
            target_dir.clone().into(),
        ),
    ];
    let zig_dir = dir.join("zig");
    match request.link_at {
        LinkAt::Here => {
            env.extend(capture_env(&request.target, &target_dir, &capture_dir)?);
            // The `cc` of a Mac compiles for the other kind of Mac as well.
            if zig::arch(&request.target).is_ok() && !own_platform()?.ends_with("-apple-darwin") {
                // The machine may have another C compiler for the Mac.
                let is_unset = |(name, _): &(String, OsString)| std::env::var_os(name).is_none();
                let tools = zig::c_tools(&request.target, &zig_dir)?;
                env.extend(tools.into_iter().filter(is_unset));
            }
        }
        LinkAt::There if request.target != own_platform()? => {
            env.extend(zig::env(&request.target, &zig_dir)?);
        }
        LinkAt::There => {}
    }
    if request.thaw {
        wrapper::thaw_in(&target_dir);
    }
    let (code, messages) = build::run_with(&cargo_args(request), &env)?;
    if code == 0
        && request.link_at == LinkAt::Here
        && let Err(e) = capture::remove_unused_inputs(&capture_dir)
    {
        eprintln!("warning: could not remove old linker inputs: {e:#}");
    }
    let answer = json!({"code": code, "made": made(&messages, &dir)?});
    println!("{answer}");
    Ok(())
}

/// Removes files that the client no longer sends from the source. Their names
/// come on stdin, relative to the source, with a zero byte after each.
pub fn forget(dir: &Path) -> Result<()> {
    let source = canonical(&dir.join("src")).with_context(|| dir.display().to_string())?;
    // A build that outlived its client may still read the files.
    let _lock = lock(&dir.join("lock"))?;
    let mut names = Vec::new();
    std::io::stdin().read_to_end(&mut names)?;
    for name in names.split(|byte| *byte == 0).filter(|n| !n.is_empty()) {
        let file = source.join(path_from(name));
        let Some(folder) = file.parent() else {
            continue;
        };
        // A symlink or `..` on the way could lead out of the source.
        let is_inside = folder.starts_with(&source)
            && canonical(folder).is_ok_and(|real| real.as_os_str() == folder.as_os_str());
        let is_file = fs::symlink_metadata(&file).is_ok_and(|f| !f.is_dir());
        if !is_inside || !is_file {
            continue;
        }
        fs::remove_file(&file).with_context(|| file.display().to_string())?;
        // An empty folder can still match a pattern in `workspace.members`.
        let above = folder.ancestors().take_while(|f| *f != source);
        for folder in above {
            if fs::remove_dir(folder).is_err() {
                break; // not empty
            }
        }
    }
    println!("{}", json!({}));
    Ok(())
}

/// Goes to `cwd` in the project's source, so that its own toolchain file and Cargo
/// configuration apply. Returns the project folder.
fn enter_source(dir: &Path, cwd: &Path) -> Result<PathBuf> {
    let dir = canonical(dir).with_context(|| dir.display().to_string())?;
    let source = dir.join("src").join(cwd);
    std::env::set_current_dir(&source).with_context(|| source.display().to_string())?;
    Ok(dir)
}

fn rustc() -> Command {
    let mut rustc = Command::new("rustc");
    let (name, value) = NO_INSTALL;
    rustc.env(name, value);
    rustc
}

fn own_platform() -> Result<String> {
    let version = stdout(rustc().arg("-vV"))?;
    let host = version.lines().find_map(|l| l.strip_prefix("host: "));
    Ok(host.context("no host in rustc -vV")?.to_string())
}

/// Makes this program the linker for the client's target.
fn capture_env(
    target: &str,
    target_dir: &Path,
    capture_dir: &Path,
) -> Result<Vec<(String, OsString)>> {
    let triple = target.replace('-', "_").to_uppercase();
    let mut env = vec![
        (
            format!("CARGO_TARGET_{triple}_LINKER"),
            std::env::current_exe()?.into(),
        ),
        (capture::DIR.to_string(), capture_dir.into()),
        // Build scripts and proc macros are outside this folder.
        (capture::ONLY.to_string(), target_dir.join(target).into()),
    ];
    let is_apple = target.contains("-apple-");
    for profile in ["DEV", "RELEASE"] {
        // Otherwise rustc may run `strip` on the file that a recorded link
        // leaves, which is not a program.
        env.push((format!("CARGO_PROFILE_{profile}_STRIP"), "none".into()));
        if is_apple {
            // The same for `dsymutil`, which only Apple targets use. On Linux,
            // split debuginfo would stop crates from being skipped.
            env.push((
                format!("CARGO_PROFILE_{profile}_SPLIT_DEBUGINFO"),
                "unpacked".into(),
            ));
        }
    }
    Ok(env)
}

/// The client's Cargo arguments, with ours before a possible `--`.
fn cargo_args(request: &RemoteBuild) -> Vec<String> {
    let mut args = vec![
        request.command.clone(),
        "--target".to_string(),
        request.target.clone(),
        MESSAGE_FORMAT.to_string(),
    ];
    // What comes after `--` is for the test programs, not for Cargo.
    let mut for_cargo = request.args.iter().take_while(|a| *a != "--");
    if request.command == "test" && !for_cargo.any(|a| a == "--no-run") {
        args.push("--no-run".to_string());
    }
    args.extend_from_slice(&request.args);
    args
}

/// Lists what Cargo made for the packages in the project. Paths are relative,
/// as the project is in another place on the client: `file` to the project
/// folder, `package_dir` to the source.
fn made(messages: &str, dir: &Path) -> Result<Vec<Json>> {
    let source = dir.join("src");
    let mut made = Vec::new();
    for line in messages.lines() {
        let Ok(message) = serde_json::from_str::<Json>(line) else {
            eprintln!("{line}"); // printed by a proc macro
            continue;
        };
        if message["reason"] != "compiler-artifact" {
            continue;
        }
        let manifest = Path::new(message["manifest_path"].as_str().context("no manifest")?);
        let Some(package_dir) = manifest
            .parent()
            .and_then(|package| package.strip_prefix(&source).ok())
        else {
            continue; // a dependency from elsewhere
        };
        for (kind, file) in products(&message) {
            let file = Path::new(file);
            let inside = file
                .strip_prefix(dir)
                .with_context(|| format!("{} is outside the project", file.display()))?;
            made.push(json!({
                "name": message["target"]["name"],
                "file": inside,
                "capture": capture::captured_id(file)?,
                "kind": kind,
                "package_dir": package_dir,
            }));
        }
    }
    Ok(made)
}

/// The files of one Cargo message that a client can use, with their kind.
fn products(message: &Json) -> Vec<(&'static str, &str)> {
    if let Some(program) = message["executable"].as_str() {
        let is_test = message["profile"]["test"] == true;
        return vec![(if is_test { "test" } else { "bin" }, program)];
    }
    let kinds = message["target"]["kind"].as_array().into_iter().flatten();
    let only_for_the_build = kinds
        .filter_map(Json::as_str)
        .any(|k| k == "custom-build" || k == "proc-macro");
    if only_for_the_build {
        return vec![];
    }
    let files = message["filenames"].as_array().into_iter().flatten();
    files
        .filter_map(Json::as_str)
        .filter(|f| !f.ends_with(".rmeta"))
        .map(|f| ("lib", f))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_never_run_on_the_build_machine() {
        let args = |rest: &[&str]| {
            cargo_args(&RemoteBuild {
                dir: PathBuf::new(),
                cwd: PathBuf::new(),
                target: "t".into(),
                link_at: LinkAt::Here,
                thaw: false,
                command: "test".into(),
                args: rest.iter().map(|a| a.to_string()).collect(),
            })
        };
        let ours = ["test", "--target", "t", MESSAGE_FORMAT];
        assert_eq!(args(&["--no-run"]), [&ours[..], &["--no-run"]].concat());
        assert_eq!(
            args(&["--", "--no-run"]),
            [&ours[..], &["--no-run", "--", "--no-run"]].concat()
        );
    }

    #[test]
    fn debuginfo_is_only_split_for_apple_targets() {
        let split = |target: &str| {
            let env = capture_env(target, Path::new("target"), Path::new("capture")).unwrap();
            let names = env.into_iter().map(|(name, _)| name);
            names.filter(|n| n.ends_with("_SPLIT_DEBUGINFO")).count()
        };
        assert_eq!(split("aarch64-apple-darwin"), 2, "dev and release");
        assert_eq!(split("x86_64-unknown-linux-gnu"), 0);
    }
}
