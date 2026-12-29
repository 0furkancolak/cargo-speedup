//! Finds the workspace, its Cargo configuration, and a realistic file to edit.

use anyhow::{Context, Result, bail};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml_edit::DocumentMut;

pub struct Project {
    pub root: PathBuf,
    /// Current directory relative to `root`: decides which package Cargo builds.
    pub rel_cwd: PathBuf,
    pub host: String,
    pub nightly: bool,
    pub sysroot: PathBuf,
    pub manifest: DocumentMut,
    /// Every Cargo config file that applies, nearest first.
    pub configs: Vec<DocumentMut>,
    /// Files to try editing, most realistic first, relative to `root`.
    pub edit_files: Vec<PathBuf>,
}

pub fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

/// Without symlinks, so that paths can be compared. On Windows this gives
/// `\\?\C:\...`, which not every tool understands, so shorten it.
pub(crate) fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    let real = path.canonicalize()?;
    let short = real.to_str().and_then(|p| p.strip_prefix(r"\\?\"));
    Ok(match short {
        Some(p) if cfg!(windows) && p.as_bytes().get(1) == Some(&b':') => p.into(),
        _ => real,
    })
}

pub(crate) fn stdout(cmd: &mut Command) -> Result<String> {
    Ok(String::from_utf8(output(cmd)?)?)
}

/// Like `stdout`, for text that may not be UTF-8.
pub(crate) fn output(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd
        .output()
        .with_context(|| format!("could not run {cmd:?}"))?;
    if !out.status.success() {
        bail!("{cmd:?} failed:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(out.stdout)
}

/// Waits until no other remote command holds this file.
pub(crate) fn lock(file: &Path) -> Result<File> {
    let lock = File::create(file).with_context(|| file.display().to_string())?;
    if lock.try_lock().is_err() {
        eprintln!("cargo-speedup: waiting for another remote build, run or test to end");
        lock.lock().with_context(|| file.display().to_string())?;
    }
    Ok(lock)
}

/// Makes one word of `arg` for a shell.
pub(crate) fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// The path that these bytes name on Unix.
#[cfg(unix)]
pub(crate) fn path_from(name: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(name).into()
}

#[cfg(not(unix))]
pub(crate) fn path_from(name: &[u8]) -> PathBuf {
    String::from_utf8_lossy(name).into_owned().into()
}

impl Project {
    pub fn find(edit: Option<&Path>) -> Result<Self> {
        let cwd = canonical(&std::env::current_dir()?)?;
        let meta: Json = serde_json::from_str(&stdout(cargo().args([
            "metadata",
            "--format-version=1",
            "--no-deps",
        ]))?)?;
        let root = canonical(Path::new(
            meta["workspace_root"]
                .as_str()
                .context("no workspace root")?,
        ))?;
        let Ok(rel_cwd) = cwd.strip_prefix(&root).map(Path::to_path_buf) else {
            bail!("run this from inside the workspace at {}", root.display());
        };
        check_path_deps(&meta, &root)?;

        let version = stdout(Command::new("rustc").arg("-vV"))?;
        let field = |name: &str| version.lines().find_map(|l| l.strip_prefix(name));
        let host = field("host: ").context("no host in rustc -vV")?.to_string();
        let nightly = field("release: ").is_some_and(|r| r.contains("nightly"));
        let sysroot = stdout(Command::new("rustc").args(["--print", "sysroot"]))?;

        let edit_files = match edit {
            Some(file) => {
                let file = canonical(file).with_context(|| format!("--edit {}", file.display()))?;
                let rel = file
                    .strip_prefix(&root)
                    .context("--edit must name a file inside the workspace")?;
                vec![rel.to_path_buf()]
            }
            None => {
                let mut files = often_changed(&root);
                files.extend(crate_roots(&meta, &root));
                files
            }
        };
        Ok(Self {
            rel_cwd,
            host,
            nightly,
            sysroot: sysroot.trim().into(),
            manifest: read_toml(&root.join("Cargo.toml"))?,
            configs: load_configs(&root)?,
            edit_files,
            root,
        })
    }
}

pub fn read_toml(path: &Path) -> Result<DocumentMut> {
    std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?
        .parse()
        .with_context(|| format!("could not parse {}", path.display()))
}

/// The measuring copy holds only the workspace, so `path = "../outside"` would break.
fn check_path_deps(meta: &Json, root: &Path) -> Result<()> {
    for p in meta["packages"].as_array().into_iter().flatten() {
        for d in p["dependencies"].as_array().into_iter().flatten() {
            let Some(path) = d["path"].as_str() else {
                continue;
            };
            let real = canonical(Path::new(path)).unwrap_or_else(|_| path.into());
            if !real.starts_with(root) {
                bail!(
                    "`{}` depends on `{path}`, which is outside the workspace; \
                     that is not supported yet",
                    p["name"].as_str().unwrap_or("?")
                );
            }
        }
    }
    Ok(())
}

fn load_configs(root: &Path) -> Result<Vec<DocumentMut>> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".cargo")));
    let mut dirs: Vec<PathBuf> = root.ancestors().map(|d| d.join(".cargo")).collect();
    if let Some(home) = home
        && !dirs.contains(&home)
    {
        dirs.push(home);
    }
    let mut configs = Vec::new();
    for dir in dirs {
        // Cargo prefers the name without an extension when both exist.
        if let Some(f) = ["config", "config.toml"]
            .iter()
            .map(|n| dir.join(n))
            .find(|f| f.is_file())
        {
            configs.push(read_toml(&f)?);
        }
    }
    Ok(configs)
}

/// The .rs files changed most often in recent history: what people really edit.
fn often_changed(root: &Path) -> Vec<PathBuf> {
    let log = stdout(Command::new("git").current_dir(root).args([
        "log",
        "-n300",
        "--no-merges",
        "--name-only",
        "--format=",
        "--relative",
        "--",
        "*.rs",
    ]));
    rank_changes(&log.unwrap_or_default())
        .into_iter()
        .filter(|f| f.components().any(|c| c.as_os_str() == "src") && root.join(f).is_file())
        .take(5)
        .collect()
}

fn rank_changes(log: &str) -> Vec<PathBuf> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for line in log.lines().filter(|l| !l.is_empty()) {
        *counts.entry(line).or_default() += 1;
    }
    // Below three changes the ranking says nothing (e.g. a shallow clone).
    let mut files: Vec<_> = counts.into_iter().filter(|(_, n)| *n >= 3).collect();
    files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    files.into_iter().map(|(f, _)| f.into()).collect()
}

fn crate_roots(meta: &Json, root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for wanted in ["lib", "bin"] {
        for p in meta["packages"].as_array().into_iter().flatten() {
            for t in p["targets"].as_array().into_iter().flatten() {
                let kinds = t["kind"].as_array().into_iter().flatten();
                let is_wanted = kinds
                    .filter_map(Json::as_str)
                    .any(|k| k == wanted || (wanted == "lib" && k.ends_with("lib")));
                let src = t["src_path"]
                    .as_str()
                    .and_then(|s| canonical(Path::new(s)).ok());
                if is_wanted
                    && let Some(rel) = src.as_deref().and_then(|s| s.strip_prefix(root).ok())
                {
                    found.push(rel.to_path_buf());
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_arguments_for_a_shell() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("$(x)"), "'$(x)'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn ranks_by_change_count_and_ignores_rare_files() {
        let log = "a.rs\nb.rs\n\nb.rs\na.rs\nb.rs\na.rs\nb.rs\nrare.rs\n";
        assert_eq!(rank_changes(log), [PathBuf::from("b.rs"), "a.rs".into()]);
    }
}
