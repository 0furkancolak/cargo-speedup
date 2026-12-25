//! Writes chosen settings to the user's files.

use crate::project::{cargo, read_toml};
use crate::settings::{File, Setting};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::DocumentMut;

fn result_file(root: &Path) -> PathBuf {
    root.join("target/cargo-speedup.json")
}

pub fn save(root: &Path, result: &serde_json::Value) -> Result<()> {
    fs::write(result_file(root), serde_json::to_string_pretty(result)?)?;
    Ok(())
}

pub fn load(root: &Path) -> Result<Vec<Setting>> {
    let text = fs::read_to_string(result_file(root))
        .context("nothing to apply yet; run `cargo speedup` first")?;
    let json: serde_json::Value = serde_json::from_str(&text)?;
    json["settings"]
        .as_array()
        .and_then(|a| a.iter().map(Setting::from_json).collect())
        .context("target/cargo-speedup.json is damaged; run `cargo speedup` again")
}

fn config_path(root: &Path) -> PathBuf {
    let old = root.join(".cargo/config");
    if old.is_file() {
        old
    } else {
        root.join(".cargo/config.toml")
    }
}

/// The settings as they would look in otherwise empty files.
pub fn snippet(settings: &[Setting]) -> Result<String> {
    let mut out = String::new();
    for (file, title) in [
        (File::Manifest, "Cargo.toml"),
        (File::Config, ".cargo/config.toml"),
    ] {
        let mut doc = DocumentMut::new();
        for s in settings.iter().filter(|s| s.file == file) {
            s.write_to(&mut doc)?;
        }
        if !doc.is_empty() {
            out += &format!("# {title}\n{}\n", doc.to_string().trim_start());
        }
    }
    Ok(out)
}

/// Returns the files changed. Puts everything back if Cargo rejects the result.
pub fn apply(root: &Path, settings: &[Setting]) -> Result<Vec<PathBuf>> {
    let mut edits = Vec::new();
    for (file, path) in [
        (File::Manifest, root.join("Cargo.toml")),
        (File::Config, config_path(root)),
    ] {
        let mine: Vec<_> = settings.iter().filter(|s| s.file == file).collect();
        if mine.is_empty() {
            continue;
        }
        let before = path
            .exists()
            .then(|| fs::read_to_string(&path))
            .transpose()?;
        let mut doc = if before.is_some() {
            read_toml(&path)?
        } else {
            DocumentMut::new()
        };
        for s in mine {
            s.write_to(&mut doc)?;
        }
        let after = doc.to_string();
        if before.as_ref() != Some(&after) {
            edits.push((path, before, after));
        }
    }
    let written = write_and_check(root, &edits);
    if let Err(e) = written {
        for (path, before, _) in &edits {
            match before {
                Some(text) => fs::write(path, text)?,
                None => {
                    let _ = fs::remove_file(path);
                }
            }
        }
        return Err(e.context("your files were put back as they were"));
    }
    Ok(edits.into_iter().map(|(p, ..)| p).collect())
}

fn write_and_check(root: &Path, edits: &[(PathBuf, Option<String>, String)]) -> Result<()> {
    for (path, _, after) in edits {
        fs::create_dir_all(path.parent().context("no parent directory")?)?;
        fs::write(path, after)?;
    }
    let out = cargo()
        .current_dir(root)
        .args(["metadata", "--no-deps", "--format-version=1"])
        .output()?;
    if !out.status.success() {
        bail!(
            "Cargo rejected the result:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}
