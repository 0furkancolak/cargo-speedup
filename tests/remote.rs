//! What a build machine does for `--remote`. Links with `cc`, so only on Unix.
#![cfg(unix)]

use serde_json::Value as Json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A project folder as it looks on the build machine.
struct Server {
    dir: PathBuf,
    target: String,
}

struct Answer {
    code: Json,
    made: Vec<Json>,
    log: String,
}

impl Answer {
    fn only(&self, kind: &str) -> &Json {
        let found: Vec<_> = self.made.iter().filter(|m| m["kind"] == kind).collect();
        assert_eq!(found.len(), 1, "{kind} in {:?}", self.made);
        found[0]
    }
}

impl Server {
    /// `app` prints a value from its build script and one from a proc macro.
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("remote")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        let server = Self {
            dir,
            target: rustc_field("host: "),
        };
        server.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mac\"]\nresolver = \"2\"\n\
             [profile.release]\nstrip = true\n",
        );
        server.write(
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\nmac = { path = \"../mac\" }\n",
        );
        server.write(
            "app/build.rs",
            "fn main() { println!(\"cargo:rustc-env=INSTALL={}\", \
             std::env::var(\"RUSTUP_AUTO_INSTALL\").unwrap()); }\n",
        );
        server.write(
            "app/src/main.rs",
            "fn main() { println!(\"install {} macro {}\", env!(\"INSTALL\"), mac::seven!()); }\n\
             #[test] fn passes() {}\n",
        );
        server.write(
            "mac/Cargo.toml",
            "[package]\nname = \"mac\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [lib]\nproc-macro = true\n",
        );
        server.write(
            "mac/src/lib.rs",
            "#[proc_macro] pub fn seven(_: proc_macro::TokenStream) -> proc_macro::TokenStream \
             { println!(\"from the macro\"); \"7\".parse().unwrap() }\n",
        );
        server
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.dir.join("src").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn build(&self, options: &[&str], command: &[&str]) -> Answer {
        let out = Command::new(env!("CARGO_BIN_EXE_cargo-speedup"))
            .args(["remote-build", "--target", &self.target, "--dir"])
            .arg(&self.dir)
            .args(options)
            .arg("--")
            .args(command)
            .output()
            .unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{log}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        let answer: Json = serde_json::from_str(&stdout).unwrap();
        Answer {
            code: answer["code"].clone(),
            made: answer["made"].as_array().unwrap().clone(),
            log,
        }
    }

    /// Repeats a recorded link like the client does, and runs the program.
    fn link_and_run(&self, made: &Json) -> String {
        let capture = self.dir.join("capture");
        let id = made["capture"].as_str().unwrap();
        let record = fs::read(capture.join("links").join(format!("{id}.json"))).unwrap();
        let entries: Vec<Json> = serde_json::from_slice(&record).unwrap();
        let program = self.dir.join("linked");
        let mut cc = Command::new("cc");
        for entry in entries {
            if let Some(arg) = entry["arg"].as_str() {
                cc.arg(arg);
            } else if let Some(input) = entry["input"].as_str() {
                let input = capture.join("in").join(input);
                let prefix = entry["prefix"].as_str().unwrap();
                cc.arg(format!("{prefix}{}", input.display()));
            } else {
                cc.arg(&program);
            }
        }
        assert!(cc.status().unwrap().success());
        output_of(&program)
    }
}

fn output_of(program: &Path) -> String {
    let out = Command::new(program).output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

fn rustc_field(name: &str) -> String {
    let out = Command::new("rustc").arg("-vV").output().unwrap();
    let version = String::from_utf8(out.stdout).unwrap();
    let value = version.lines().find_map(|l| l.strip_prefix(name));
    value.unwrap().to_string()
}

#[test]
fn link_steps_are_captured_but_build_scripts_run() {
    let server = Server::new("capture");
    let printed = "install 0 macro 7\n";

    let built = server.build(&["--link", "here"], &["build"]);
    assert_eq!(built.code, 0, "{}", built.log);
    assert!(built.log.contains("from the macro"), "{}", built.log);
    let app = built.only("bin");
    assert_eq!(app["name"], "app");
    assert_eq!(app["package_dir"], "app");
    let file = format!("target/{}/debug/app", server.target);
    assert_eq!(app["file"], file.as_str());
    assert_eq!(server.link_and_run(app), printed);
    let links = fs::read_dir(server.dir.join("capture/links")).unwrap();
    assert_eq!(links.count(), 1, "only the program is captured");

    // `strip` would fail on the file that stands for the program.
    let release = server.build(&["--link", "here"], &["build", "--release"]);
    assert_eq!(release.code, 0, "{}", release.log);
    assert!(!release.log.contains("strip"), "{}", release.log);
    assert_eq!(server.link_and_run(release.only("bin")), printed);

    let there = server.build(&["--link", "there"], &["build"]);
    assert_eq!(there.code, 0, "{}", there.log);
    assert_eq!(there.only("bin")["capture"], Json::Null);
    assert_eq!(output_of(&server.dir.join(file)), printed);
}

#[test]
fn variants_of_a_program_are_told_apart() {
    let server = Server::new("variants");
    server.write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         [features]\nx = []\n",
    );
    server.write(
        "app/src/main.rs",
        "fn main() { println!(\"x is {}\", cfg!(feature = \"x\")); }\n",
    );
    let printed = |features: &[&str]| {
        let command = [&["build", "-p", "app"], features].concat();
        let built = server.build(&["--link", "here"], &command);
        assert_eq!(built.code, 0, "{}", built.log);
        server.link_and_run(built.only("bin"))
    };
    assert_eq!(printed(&[]), "x is false\n");
    assert_eq!(printed(&["--features", "x"]), "x is true\n");
    // Cargo still has this one and links nothing.
    assert_eq!(printed(&[]), "x is false\n");
}

#[test]
fn an_example_may_have_the_name_of_a_program() {
    let server = Server::new("example");
    server.write("app/src/main.rs", "fn main() { println!(\"program\"); }\n");
    server.write(
        "app/examples/app.rs",
        "fn main() { println!(\"example\"); }\n",
    );
    let built = server.build(&["--link", "here"], &["build", "--bins", "--examples"]);
    assert_eq!(built.code, 0, "{}", built.log);
    assert_eq!(built.made.len(), 2, "{:?}", built.made);
    for made in &built.made {
        let is_example = made["file"].as_str().unwrap().contains("/examples/");
        let expected = if is_example { "example\n" } else { "program\n" };
        assert_eq!(server.link_and_run(made), expected);
    }
    assert_ne!(built.made[0]["capture"], built.made[1]["capture"]);
}

#[test]
fn links_are_captured_when_the_project_sets_a_build_folder() {
    let server = Server::new("build-dir");
    server.write(".cargo/config.toml", "[build]\nbuild-dir = \"elsewhere\"\n");
    let built = server.build(&["--link", "here"], &["build"]);
    assert_eq!(built.code, 0, "{}", built.log);
    assert_eq!(
        server.link_and_run(built.only("bin")),
        "install 0 macro 7\n"
    );
    assert!(!server.dir.join("src/elsewhere").exists());
}

#[test]
fn crates_above_a_private_edit_are_skipped() {
    let server = Server::new("skip");
    let package = |name: &str, dependencies: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\n{dependencies}"
        )
    };
    server.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"mid\", \"low\"]\nresolver = \"2\"\n",
    );
    server.write("low/Cargo.toml", &package("low", ""));
    server.write("low/src/lib.rs", "pub fn low() -> u32 { 7 }\n");
    server.write(
        "mid/Cargo.toml",
        &package("mid", "low = { path = \"../low\" }\n"),
    );
    server.write("mid/src/lib.rs", "pub fn mid() -> u32 { low::low() }\n");
    server.write(
        "app/Cargo.toml",
        &package("app", "mid = { path = \"../mid\" }\n"),
    );
    server.write(
        "app/src/main.rs",
        "fn main() { println!(\"{}\", mid::mid()); }\n",
    );
    let first = server.build(&["--link", "here"], &["build"]);
    assert_eq!(first.code, 0, "{}", first.log);
    assert_eq!(server.link_and_run(first.only("bin")), "7\n");

    server.write("low/src/lib.rs", "pub fn low() -> u32 { 80 }\n");
    let second = server.build(&["--link", "here"], &["build"]);
    assert_eq!(second.code, 0, "{}", second.log);
    assert!(
        second.log.contains("cargo-speedup: skipped 1 crate"),
        "{}",
        second.log
    );
    assert_eq!(server.link_and_run(second.only("bin")), "80\n");
}

#[test]
fn tests_are_built_but_not_run_and_errors_are_reported() {
    let server = Server::new("modes");
    let tests = server.build(&["--link", "here"], &["test", "-p", "app", "--", "passes"]);
    assert_eq!(tests.code, 0, "{}", tests.log);
    assert!(server.link_and_run(tests.only("test")).contains("1 passed"));

    server.write("app/src/main.rs", "fn main() { missing() }\n");
    let broken = server.build(&["--link", "here", "--thaw"], &["check"]);
    assert_ne!(broken.code, 0);
    assert!(broken.made.is_empty(), "{:?}", broken.made);
    assert!(
        broken.log.contains("cannot find function"),
        "{}",
        broken.log
    );
}

#[test]
fn check_reports_the_rust_of_the_project() {
    let server = Server::new("check");
    let check = |target: &str| -> Json {
        let out = Command::new(env!("CARGO_BIN_EXE_cargo-speedup"))
            .args(["remote-check", "--dir"])
            .arg(&server.dir)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let expected = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "host": server.target,
        "release": rustc_field("release: "),
        "commit": rustc_field("commit-hash: "),
        "has_target": true,
        "has_cc": true,
    });
    assert_eq!(check(&server.target), expected);
    assert_eq!(check("no-such-target")["has_target"], false);
}
