//! Compiles C code and links programs for macOS on a build machine that is not
//! a Mac, with Zig through `cargo-zigbuild`.

use crate::project::{shell_quote, stdout};
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Makes this program run one of Zig's tools; a target and the tool follow.
pub const COMMAND: &str = "remote-zig";

const C_COMPILER: &str = "cc";
const CXX_COMPILER: &str = "c++";
const ARCHIVER: &str = "ar";

/// How Zig complains about what may be in Apple's SDK.
const NOT_IN_ZIG: [&str; 2] = [
    "unable to find system framework",
    "unable to find dynamic system library",
];

/// Zig's name for the processor of a target of rustc that it can link for.
pub fn arch(target: &str) -> Result<&'static str> {
    Ok(match target {
        "aarch64-apple-darwin" => "aarch64",
        "x86_64-apple-darwin" => "x86_64",
        _ => bail!(
            "when the two machines differ, --link there works only for macOS programs, \
             not for {target}"
        ),
    })
}

/// If this machine has both `cargo-zigbuild` and Zig.
pub fn is_installed() -> bool {
    let version = zig(C_COMPILER).arg("--version").output();
    version.is_ok_and(|v| v.status.success())
}

fn zig(tool: &str) -> Command {
    let mut zig = Command::new("cargo-zigbuild");
    zig.args(["zig", tool, "--"]);
    zig
}

/// Variables that make build scripts compile C code for `target` with Zig, and
/// just for that. Writes the programs that they name into `dir`.
pub fn c_tools(target: &str, dir: &Path) -> Result<Vec<(String, OsString)>> {
    fs::create_dir_all(dir)?;
    let name = target.replace('-', "_");
    let mut env = Vec::new();
    for (variable, tool) in [("CC", C_COMPILER), ("CXX", CXX_COMPILER), ("AR", ARCHIVER)] {
        let script = write_script(target, tool, dir)?;
        env.push((format!("{variable}_{name}"), script.into()));
    }
    Ok(env)
}

/// Like `c_tools`, and makes Cargo link programs for `target` with Zig too.
pub fn env(target: &str, dir: &Path) -> Result<Vec<(String, OsString)>> {
    arch(target)?;
    let mut env = c_tools(target, dir)?;
    let name = target.replace('-', "_").to_uppercase();
    let linker = dir.join(C_COMPILER);
    env.push((format!("CARGO_TARGET_{name}_LINKER"), linker.into()));
    for profile in ["DEV", "RELEASE"] {
        // Otherwise rustc runs `dsymutil`, which only a Mac has.
        env.push((
            format!("CARGO_PROFILE_{profile}_SPLIT_DEBUGINFO"),
            "unpacked".into(),
        ));
    }
    Ok(env)
}

/// A program without arguments of its own, as the variables only take a path.
fn write_script(target: &str, tool: &str, dir: &Path) -> Result<PathBuf> {
    let this_program = std::env::current_exe()?;
    let this_program = this_program.to_str().context("odd path of cargo-speedup")?;
    let script = dir.join(tool);
    let text = format!(
        "#!/bin/sh\nexec {} {COMMAND} {target} {tool} \"$@\"\n",
        shell_quote(this_program)
    );
    fs::write(&script, text).with_context(|| script.display().to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    }
    Ok(script)
}

/// Runs in place of a tool. `args` start after `COMMAND`.
pub fn main(args: &[OsString]) -> ! {
    let code = run(args).unwrap_or_else(|e| {
        eprintln!("error: cargo-speedup: {e:#}");
        1
    });
    std::process::exit(code)
}

fn run(args: &[OsString]) -> Result<i32> {
    let [target, tool, args @ ..] = args else {
        bail!("`{COMMAND}` needs a target and a tool");
    };
    let target = target.to_str().context("odd target")?;
    let tool = tool.to_str().context("odd tool")?;
    let mut zig = zig(tool);
    if tool != ARCHIVER {
        // Zig checks for undefined behavior unless told otherwise, with calls
        // to its own runtime that the Mac's linker does not find.
        zig.args(["-target", &zig_target(target)?, "-fno-sanitize=undefined"]);
    }
    let done = zig
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .output();
    if let Ok(done) = &done {
        std::io::stderr().write_all(&done.stderr)?;
    }
    let has_worked = done.as_ref().is_ok_and(|d| d.status.success());
    if !has_worked && !is_installed() {
        bail!(
            "C code for macOS needs cargo-zigbuild and Zig on the build machine. \
             To install cargo-zigbuild there:\n  \
             cargo install --locked cargo-zigbuild\n\
             Zig must be on the PATH there. To get it: https://ziglang.org/download/"
        );
    }
    let done = done.context("cargo-zigbuild")?;
    if !has_worked && may_need_apple_sdk(&String::from_utf8_lossy(&done.stderr)) {
        // A build script may link as well, also in a build without `--link there`.
        eprintln!(
            "cargo-speedup: this may need Apple's SDK, which the build machine does not have. \
             Without `--link there`, programs are linked on the Mac, which has it."
        );
    }
    Ok(done.status.code().unwrap_or(1))
}

/// Asks rustc each time: a project may set the version for its build in Cargo's
/// configuration, which only the programs that Cargo starts get to see.
fn zig_target(target: &str) -> Result<String> {
    let arch = arch(target)?;
    let mut rustc = Command::new("rustc");
    let printed = stdout(rustc.args(["--print", "deployment-target", "--target", target]))?;
    let (_, version) = printed
        .trim_end()
        .split_once('=')
        .with_context(|| format!("odd deployment target: {printed}"))?;
    Ok(format!("{arch}-macos.{version}-none"))
}

fn may_need_apple_sdk(messages: &str) -> bool {
    NOT_IN_ZIG.iter().any(|m| messages.contains(m))
}
