//! A single Cargo setting: usable as a `--config` argument while measuring,
//! and as an edit to `Cargo.toml` / `.cargo/config.toml` when applying.

use anyhow::{Context, Result, bail};
use serde_json::{Value as Json, json};
use toml_edit::{DocumentMut, Item, Table, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum File {
    Manifest,
    Config,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    pub file: File,
    pub path: Vec<String>,
    /// The value, as TOML source.
    pub value: String,
}

impl Setting {
    pub fn new(file: File, path: &[&str], value: &str) -> Self {
        Self {
            file,
            path: path.iter().map(|s| s.to_string()).collect(),
            value: value.to_string(),
        }
    }

    fn key(&self) -> String {
        let bare = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        self.path
            .iter()
            .map(|s| if bare(s) { s.clone() } else { format!("{s:?}") })
            .collect::<Vec<_>>()
            .join(".")
    }

    /// `key=value`, as accepted by `cargo --config`.
    pub fn cli_arg(&self) -> String {
        format!("{}={}", self.key(), self.value)
    }

    fn parsed(&self) -> Result<Value> {
        self.value
            .parse::<Value>()
            .with_context(|| format!("invalid TOML value `{}`", self.value))
    }

    /// Whether `doc` already contains this exact setting.
    pub fn is_set_in(&self, doc: &DocumentMut) -> bool {
        let Some(item) = lookup(doc, &self.path) else {
            return false;
        };
        let (Some(have), Ok(want)) = (item.as_value(), self.parsed()) else {
            return false;
        };
        match (have.as_array(), want.as_array()) {
            (Some(have), Some(want)) => {
                let have: Vec<_> = have.iter().map(plain).collect();
                want.iter().all(|v| have.contains(&plain(v)))
            }
            _ => plain(have) == plain(&want),
        }
    }

    /// Write the setting into `doc`. Arrays are extended, other values replaced.
    pub fn write_to(&self, doc: &mut DocumentMut) -> Result<()> {
        if self.is_set_in(doc) {
            return Ok(());
        }
        let value = self.parsed()?;
        let (last, parents) = self.path.split_last().context("empty setting path")?;
        let mut table: &mut dyn toml_edit::TableLike = doc.as_table_mut();
        for part in parents {
            table = table
                .entry(part)
                .or_insert_with(|| {
                    let mut t = Table::new();
                    t.set_implicit(true);
                    Item::Table(t)
                })
                .as_table_like_mut()
                .with_context(|| format!("`{part}` in `{}` is not a table", self.key()))?;
        }
        match (table.get_mut(last), value.as_array()) {
            (Some(existing), Some(new)) => {
                let Some(array) = existing.as_array_mut() else {
                    bail!("`{}` exists but is not an array", self.key());
                };
                for v in new.iter() {
                    array.push(v.clone());
                }
            }
            (Some(existing), None) => {
                // Keep a trailing comment on the replaced value.
                let decor = existing.as_value().map(|v| v.decor().clone());
                let mut value = value;
                if let Some(decor) = decor {
                    *value.decor_mut() = decor;
                }
                *existing = Item::Value(value);
            }
            (None, _) => {
                table.insert(last, Item::Value(value));
            }
        }
        Ok(())
    }

    pub fn to_json(&self) -> Json {
        let file = match self.file {
            File::Manifest => "manifest",
            File::Config => "config",
        };
        json!({"file": file, "path": self.path, "value": self.value})
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        Some(Self {
            file: match v["file"].as_str()? {
                "manifest" => File::Manifest,
                "config" => File::Config,
                _ => return None,
            },
            path: v["path"]
                .as_array()?
                .iter()
                .map(|s| s.as_str().map(str::to_string))
                .collect::<Option<_>>()?,
            value: v["value"].as_str()?.to_string(),
        })
    }
}

pub fn lookup<'a>(doc: &'a DocumentMut, path: &[String]) -> Option<&'a Item> {
    let mut item = doc.as_item();
    for part in path {
        item = item.as_table_like()?.get(part)?;
    }
    Some(item)
}

/// The value without surrounding whitespace or comments, for comparison.
fn plain(v: &Value) -> String {
    let mut v = v.clone();
    v.decor_mut().clear();
    // `debug = false`/`0` and friends mean the same thing to Cargo.
    match v.to_string().trim() {
        "false" | "0" | "\"none\"" => "0".into(),
        "true" | "2" | "\"full\"" => "2".into(),
        other => other.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_when_needed() {
        let s = Setting::new(
            File::Manifest,
            &["profile", "dev", "package", "*", "debug"],
            "false",
        );
        assert_eq!(s.cli_arg(), r#"profile.dev.package."*".debug=false"#);
    }

    #[test]
    fn write_keeps_comments_and_formatting() {
        let src =
            "[package]\nname = \"x\" # keep\n\n[profile.dev]\nopt-level = 1\ndebug = true # why\n";
        let mut doc: DocumentMut = src.parse().unwrap();
        Setting::new(
            File::Manifest,
            &["profile", "dev", "debug"],
            "\"line-tables-only\"",
        )
        .write_to(&mut doc)
        .unwrap();
        Setting::new(
            File::Manifest,
            &["profile", "dev", "package", "*", "debug"],
            "false",
        )
        .write_to(&mut doc)
        .unwrap();
        assert_eq!(
            doc.to_string(),
            "[package]\nname = \"x\" # keep\n\n[profile.dev]\nopt-level = 1\n\
             debug = \"line-tables-only\" # why\n\n[profile.dev.package.\"*\"]\ndebug = false\n"
        );
    }

    #[test]
    fn arrays_are_extended_once() {
        let mut doc: DocumentMut = "[build]\nrustflags = [\"-Ca\"]\n".parse().unwrap();
        let s = Setting::new(File::Config, &["build", "rustflags"], r#"["-Cb"]"#);
        s.write_to(&mut doc).unwrap();
        s.write_to(&mut doc).unwrap();
        assert_eq!(doc.to_string(), "[build]\nrustflags = [\"-Ca\", \"-Cb\"]\n");
    }

    #[test]
    fn false_and_zero_are_the_same_debug_level() {
        let doc: DocumentMut = "profile.dev.debug = 0".parse().unwrap();
        assert!(
            Setting::new(File::Manifest, &["profile", "dev", "debug"], "false").is_set_in(&doc)
        );
    }

    #[test]
    fn json_round_trip() {
        let s = Setting::new(File::Config, &["build", "rustflags"], r#"["-Cb"]"#);
        assert_eq!(Setting::from_json(&s.to_json()), Some(s));
    }
}
