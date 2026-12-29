//! Links programs for macOS on a build machine that is not a Mac, with Zig
//! through `cargo-zigbuild`.

use crate::project::stdout;
use crate::remote::shell_quote;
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

/// How Zig complains about what only Apple's SDK has.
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

/// Variables that make Cargo and build scripts use Zig for `target`, and just
/// for that. Writes the programs that they name into `dir`.
pub fn env(target: &str, dir: &Path) -> Result<Vec<(String, OsString)>> {
    arch(target)?;
    fs::create_dir_all(dir)?;
    let c_compiler = write_script(target, C_COMPILER, dir)?;
    let cxx_compiler = write_script(target, CXX_COMPILER, dir)?;
    let archiver = write_script(target, ARCHIVER, dir)?;
    let name = target.replace('-', "_");
    let mut env = vec![
        (
            format!("CARGO_TARGET_{}_LINKER", name.to_uppercase()),
            c_compiler.clone().into(),
        ),
        (format!("CC_{name}"), c_compiler.into()),
        (format!("CXX_{name}"), cxx_compiler.into()),
        (format!("AR_{name}"), archiver.into()),
    ];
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
        zig.args(["-target", &zig_target(target)?]);
    }
    let done = zig
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .output()
        .context("cargo-zigbuild")?;
    std::io::stderr().write_all(&done.stderr)?;
    if !done.status.success() && needs_apple_sdk(&String::from_utf8_lossy(&done.stderr)) {
        eprintln!(
            "cargo-speedup: this needs Apple's SDK, which the build machine does not have. \
             Leave out `--link there`, so that the Mac links."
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

fn needs_apple_sdk(messages: &str) -> bool {
    NOT_IN_ZIG.iter().any(|m| messages.contains(m))
}
