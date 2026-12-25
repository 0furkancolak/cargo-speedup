//! Runs the real binary on a tiny workspace. Slow-ish: it does real builds.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn project(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    let write = |file: &str, text: &str| {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"util\"]\nresolver = \"2\"\n",
    );
    write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         [dependencies]\nutil = { path = \"../util\" }\n",
    );
    // Strict lints must not trip over the probe that is added to the file.
    write(
        "app/src/main.rs",
        "#![forbid(unsafe_code)]\n#![deny(warnings, missing_docs)]\n//! App.\n\
         fn main() { println!(\"{}\", util::two()); }\n// no newline at the end",
    );
    write(
        "util/Cargo.toml",
        "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        "util/src/lib.rs",
        "pub fn two() -> u32 { if cfg!(mine) { 2 } else { 0 } }\n",
    );
    // Building fails unless this flag still arrives, exactly once.
    write(
        ".cargo/config.toml",
        "[build]\nrustflags = [\"--cfg\", \"mine\"] # keep\n",
    );
    write(
        "util/build.rs",
        "fn main() {\n let f = std::env::var(\"CARGO_ENCODED_RUSTFLAGS\").unwrap();\n \
         assert_eq!(f.matches(\"mine\").count(), 1, \"{f}\");\n}\n",
    );
    root
}

fn speedup(cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-speedup"));
    for var in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"] {
        cmd.env_remove(var);
    }
    cmd.current_dir(cwd)
        .arg("speedup")
        .args(args)
        .output()
        .unwrap()
}

/// Every file outside target/, with its contents.
fn snapshot(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for e in fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            if path.file_name().unwrap() != "target" {
                snapshot(&path, out);
            }
        } else {
            out.push((path.clone(), fs::read_to_string(path).unwrap()));
        }
    }
    out.sort();
}

#[test]
fn measures_without_touching_the_project() {
    let root = project("untouched");
    let (mut before, mut after) = (vec![], vec![]);
    snapshot(&root, &mut before);
    // From a member directory, as people do.
    let out = speedup(&root.join("app"), &["--runs", "3", "--json"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(!err.contains("does not work here"), "{err}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let tried: Vec<_> = json["tried"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["id"])
        .collect();
    assert!(tried.iter().any(|t| *t == "no-debug"), "{tried:?}");
    snapshot(&root, &mut after);
    assert_eq!(before, after);
    assert!(
        !root.join("target/cargo-speedup").exists(),
        "copy left behind"
    );
}

#[test]
fn apply_writes_saved_settings_and_keeps_the_rest() {
    let root = project("apply");
    assert!(
        !speedup(&root, &["apply"]).status.success(),
        "nothing saved yet"
    );
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(
        root.join("target/cargo-speedup.json"),
        r#"{"settings":[
            {"file":"manifest","path":["profile","dev","debug"],"value":"false"},
            {"file":"config","path":["build","rustflags"],"value":"[\"-Cfoo\"]"}]}"#,
    )
    .unwrap();
    assert!(speedup(&root, &["apply"]).status.success());
    let config = fs::read_to_string(root.join(".cargo/config.toml")).unwrap();
    assert_eq!(
        config,
        "[build]\nrustflags = [\"--cfg\", \"mine\", \"-Cfoo\"] # keep\n"
    );
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(
        manifest.ends_with("[profile.dev]\ndebug = false\n"),
        "{manifest}"
    );
}

#[test]
fn a_rejected_result_is_rolled_back() {
    let root = project("rollback");
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(
        root.join("target/cargo-speedup.json"),
        r#"{"settings":[{"file":"manifest","path":["profile","dev","debug"],"value":"\"nonsense\""}]}"#,
    )
    .unwrap();
    let before = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(!speedup(&root, &["apply"]).status.success());
    assert_eq!(fs::read_to_string(root.join("Cargo.toml")).unwrap(), before);
}
