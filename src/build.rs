//! `cargo speedup build` and friends: Cargo with our rustc wrapper.

use crate::project::cargo;
use crate::wrapper::LOG;
use anyhow::{Result, bail};
use std::fs;

pub fn run(args: &[String]) -> Result<i32> {
    for var in [
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ] {
        if std::env::var_os(var).is_some_and(|v| !v.is_empty()) {
            bail!("{var} is already set; only one workspace wrapper can be used");
        }
    }
    let log = std::env::temp_dir().join(format!("cargo-speedup-{}.log", std::process::id()));
    let mut code = 1;
    for attempt in 0..2 {
        let _ = fs::remove_file(&log);
        let status = cargo()
            .args(args)
            .env("RUSTC_WORKSPACE_WRAPPER", std::env::current_exe()?)
            .env(LOG, &log)
            .status()?;
        code = status.code().unwrap_or(1);
        let text = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        if code != 0 && attempt == 0 && text.lines().any(|l| l == "retry") {
            eprintln!("cargo-speedup: a full rebuild is needed after all; retrying");
            continue;
        }
        let count = |what: &str| text.lines().filter(|l| l.starts_with(what)).count();
        let reused = count("reused ");
        if reused > 0 {
            eprintln!("cargo-speedup: skipped {reused} crates that the change cannot affect");
        }
        break;
    }
    Ok(code)
}
