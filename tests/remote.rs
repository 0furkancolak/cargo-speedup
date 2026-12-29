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

    fn command(&self, name: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-speedup"));
        command.args([name, "--dir"]).arg(&self.dir);
        command
    }

    fn build(&self, options: &[&str], command: &[&str]) -> Answer {
        let out = self
            .command("remote-build")
            .args(["--target", &self.target])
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

/// One may be left over from a client that was cut off.
#[test]
fn another_build_of_the_project_on_the_server_is_waited_for() {
    use std::io::{BufRead, Read};
    use std::process::Stdio;
    let server = Server::new("server-lock");
    server.write("app/src/old.rs", "");
    let held = fs::File::create(server.dir.join("lock")).unwrap();
    held.lock().unwrap();
    let names = server.dir.join("names");
    fs::write(&names, "app/src/old.rs\0").unwrap();

    let mut check = server.command("remote-check");
    let checked = ran(check.arg(&server.target));
    assert_eq!(checked.code, Some(0), "{}", checked.log);
    assert_eq!(checked.log, "", "it only reads");

    let mut build = server.command("remote-build");
    build.args([
        "--target",
        &server.target,
        "--link",
        "here",
        "--",
        "build",
        "-p",
        "mac",
    ]);
    let mut forget = server.command("remote-forget");
    forget.stdin(fs::File::open(&names).unwrap());
    let mut waiting: Vec<_> = [build, forget]
        .iter_mut()
        .map(|command| {
            let command = command.stdout(Stdio::null()).stderr(Stdio::piped());
            let mut started = command.spawn().unwrap();
            let mut log = std::io::BufReader::new(started.stderr.take().unwrap());
            let mut first_line = String::new();
            log.read_line(&mut first_line).unwrap();
            (started, log, first_line)
        })
        .collect();
    let is_there = server.dir.join("src/app/src/old.rs").exists();
    let is_built = server.dir.join("target").exists();
    held.unlock().unwrap();
    for (started, log, text) in &mut waiting {
        log.read_to_string(text).unwrap();
        assert!(started.wait().unwrap().success(), "{text}");
        assert_eq!(text.matches("waiting for another").count(), 1, "{text}");
    }
    assert!(is_there && !is_built, "both waited");
    assert!(!server.dir.join("src/app/src/old.rs").exists());
    assert!(server.dir.join("target").exists());
}

#[test]
fn check_reports_the_rust_of_the_project() {
    let server = Server::new("check");
    let check = |target: &str| -> Json {
        let out = server.command("remote-check").arg(target).output().unwrap();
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

/// The name that the client gives the build machine.
const HOST: &str = "builder";

/// A checkout on the client, and a build machine behind an `ssh` that runs its
/// command on this machine, in another home folder.
struct Client {
    dir: PathBuf,
    target: String,
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    log: String,
}

impl Client {
    /// app -> mid -> low; `app` prints what `low` returns. `other` stands alone.
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("client")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        let client = Self {
            dir,
            target: rustc_field("host: "),
        };
        for folder in ["home/.ssh", "bin", "server/.cargo/bin"] {
            fs::create_dir_all(client.dir.join(folder)).unwrap();
        }
        client.serve_with(&format!(
            "cd '{0}' && HOME='{0}' exec sh -c \"$*\"",
            client.server_home().display()
        ));
        let speedup = client.server_home().join(".cargo/bin/cargo-speedup");
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_cargo-speedup"), speedup).unwrap();

        let package = |name: &str, dependencies: &str| {
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                 [dependencies]\n{dependencies}"
            )
        };
        client.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mid\", \"low\", \"other\"]\nresolver = \"2\"\n",
        );
        client.write(".gitignore", "/target\n");
        client.write("low/Cargo.toml", &package("low", ""));
        client.write("low/src/lib.rs", "pub fn low() -> u32 { 7 }\n");
        client.write(
            "mid/Cargo.toml",
            &package("mid", "low = { path = \"../low\" }\n"),
        );
        client.write("mid/src/lib.rs", "pub fn mid() -> u32 { low::low() }\n");
        client.write(
            "app/Cargo.toml",
            &package("app", "mid = { path = \"../mid\" }\n"),
        );
        client.write(
            "app/src/main.rs",
            "fn main() { println!(\"{}\", mid::mid()); }\n",
        );
        client.write("other/Cargo.toml", &package("other", ""));
        client.write("other/src/main.rs", "fn main() {}\n");
        client.git(&["init", "-q"]);
        client
    }

    fn root(&self) -> PathBuf {
        self.dir.join("project")
    }

    fn server_home(&self) -> PathBuf {
        self.dir.join("server")
    }

    /// The only project folder on the build machine.
    fn server_source(&self) -> PathBuf {
        let projects = self.server_home().join(".cache/cargo-speedup");
        let found: Vec<_> = fs::read_dir(projects).unwrap().collect();
        assert_eq!(found.len(), 1);
        found[0].as_ref().unwrap().path().join("src")
    }

    /// Installs an `ssh` that skips its options and the host, writes down the
    /// command, and then does `then`.
    fn serve_with(&self, then: &str) {
        let script = format!(
            "while [ \"$1\" != {HOST} ]; do shift; done\nshift\n\
             echo \"$*\" >> '{}'\n{then}\n",
            self.dir.join("commands").display()
        );
        write_script(&self.dir.join("bin/ssh"), &script);
    }

    /// Everything that was sent to the build machine's shell.
    fn commands(&self) -> String {
        fs::read_to_string(self.dir.join("commands")).unwrap_or_default()
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.root().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A command as the user of the client would start it.
    fn command(&self, program: &str) -> Command {
        // Not rustup's `cargo`: it looks for its toolchains in the home folder.
        let mut path = vec![
            self.dir.join("bin"),
            Path::new(&rustc_sysroot()).join("bin"),
        ];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let mut command = Command::new(program);
        command
            .current_dir(self.root())
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("HOME", self.dir.join("home"));
        for name in [
            "CARGO_HOME",
            "CARGO_TARGET_DIR",
            "CARGO_SPEEDUP_REMOTE",
            "RUSTUP_TOOLCHAIN",
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_BUILD_RUSTFLAGS",
            "CARGO_BUILD_TARGET",
        ] {
            command.env_remove(name);
        }
        // Each of them brings a warning that is not part of the test.
        for (name, _) in std::env::vars_os() {
            if name.as_encoded_bytes().starts_with(b"CARGO_PROFILE_") {
                command.env_remove(name);
            }
        }
        command
    }

    fn git(&self, args: &[&str]) {
        let ran = ran(self.command("git").args(args));
        assert_eq!(ran.code, Some(0), "git {args:?}: {}", ran.log);
    }

    fn speedup(&self) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_cargo-speedup"));
        command.arg("speedup");
        command
    }

    /// Runs `cargo speedup` with these arguments and the build machine.
    fn remote(&self, args: &[&str]) -> Ran {
        let (command, rest) = args.split_first().unwrap();
        // Before a possible `--` in the rest.
        let remote = [command, "--remote", HOST];
        ran(self.speedup().args(remote).args(rest))
    }

    fn build(&self, args: &[&str]) -> Ran {
        let built = self.remote(&[&["build"], args].concat());
        assert_eq!(built.code, Some(0), "{}", built.log);
        built
    }

    fn product(&self, name: &str) -> PathBuf {
        self.root()
            .join("target")
            .join(&self.target)
            .join("debug")
            .join(name)
    }

    /// What `app` prints after a build by Cargo alone, on this machine.
    fn output_of_a_local_build(&self) -> String {
        let built = ran(self
            .command("cargo")
            .args(["build", "--target-dir", "target/local"]));
        assert_eq!(built.code, Some(0), "{}", built.log);
        output_of(&self.root().join("target/local/debug/app"))
    }
}

fn ran(command: &mut Command) -> Ran {
    let out = command.output().unwrap();
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        log: String::from_utf8(out.stderr).unwrap(),
    }
}

fn rustc_sysroot() -> String {
    let out = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    let sysroot = String::from_utf8(out.stdout).unwrap();
    sysroot.trim_end().to_string()
}

/// Where this machine has the program.
fn path_of(program: &str) -> String {
    let found = ran(Command::new("sh").args(["-c", &format!("command -v {program}")]));
    found.stdout.trim_end().to_string()
}

fn write_script(file: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::remove_file(file); // it may be a link to the real program
    fs::write(file, format!("#!/bin/sh\n{text}")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn remote_build_makes_the_same_program() {
    let client = Client::new("same");
    let options = ["--link", "here", "--config", "env.NOTE=\"it's $(exit 9)\""];
    client.build(&options);
    assert_eq!(
        output_of(&client.product("app")),
        client.output_of_a_local_build()
    );

    client.write("low/src/lib.rs", "pub fn low() -> u32 { 80 }\n");
    let second = client.build(&options);
    assert!(second.log.contains("skipped"), "{}", second.log);
    assert_eq!(output_of(&client.product("app")), "80\n");
    assert_eq!(client.output_of_a_local_build(), "80\n");
    let made_by_us = client.root().join("target/CACHEDIR.TAG");
    assert!(made_by_us.is_file(), "local builds need it to skip crates");

    client.write("low/src/lib.rs", "pub fn low() -> u32 { \"x\" }\n");
    let broken = client.remote(&["build"]);
    assert_eq!(broken.code, Some(101), "{}", broken.log);
    assert!(broken.log.contains("mismatched types"), "{}", broken.log);
}

#[test]
fn same_size_edit_in_the_same_second_is_seen() {
    let client = Client::new("same-size");
    let file = client.root().join("low/src/lib.rs");
    for link in ["here", "there"] {
        client.write("low/src/lib.rs", "pub fn low() -> u32 { 7 }\n");
        client.build(&["--link", link]);
        assert_eq!(output_of(&client.product("app")), "7\n");

        let before = fs::metadata(&file).unwrap().modified().unwrap();
        client.write("low/src/lib.rs", "pub fn low() -> u32 { 8 }\n");
        let edited = fs::File::options().write(true).open(&file).unwrap();
        edited.set_modified(before).unwrap();
        client.build(&["--link", link]);
        assert_eq!(output_of(&client.product("app")), "8\n", "{link}");
    }
}

#[test]
fn ignored_and_deleted_files_are_not_on_the_server() {
    let client = Client::new("ignored");
    // The target folder is not in here: it must stay at home all the same.
    client.write(
        ".gitignore",
        ".env\n*.secret\n/private/\nIcon[\r]\n/vendor/\n",
    );
    let ignored = [
        ".env",
        "low/.env",
        "private/key",
        "untracked/.env",
        "a*b?c[d].secret",
        "back\\slash.secret",
        "back\\slash*.secret",
        "two\nlines.secret",
        "ends with a return\r.secret",
        "Icon\r",
        // On macOS, Git would list this name with the accent composed.
        "e\u{301}.secret",
    ];
    for file in ignored {
        client.write(file, "secret");
    }
    client.write("untracked/plain", "");
    client.write("Icons/f", "");
    client.write("low/src/part2.rs", "");
    // Refused as long as Git does not ignore it.
    client.git(&["init", "-q", "vendor/nested"]);
    client.write("vendor/nested/key", "secret");
    client.git(&["add", "low"]);
    client.build(&["--link", "here"]);
    let source = client.server_source();
    for file in ignored {
        assert!(!source.join(file).exists(), "{file:?}");
    }
    for folder in [".git", "target", "vendor"] {
        assert!(!source.join(folder).exists(), "{folder}");
    }
    assert!(source.join("untracked/plain").exists());
    assert!(source.join("Icons/f").exists());
    assert!(source.join("low/src/part2.rs").exists());

    fs::remove_file(client.root().join("low/src/part2.rs")).unwrap();
    client.build(&["--link", "here"]);
    assert!(!source.join("low/src/part2.rs").exists());
}

#[test]
fn repositories_inside_the_repository_are_refused() {
    let client = Client::new("submodules");
    let refused = |why: &str| {
        let built = client.remote(&["build"]);
        assert_eq!(built.code, Some(1), "{}", built.log);
        assert!(built.log.contains(why), "{}", built.log);
        assert_eq!(client.commands(), "");
    };
    client.write("vendor/nested/.env", "secret");
    client.write("vendor/nested/.gitignore", ".env\n");
    client.git(&["init", "-q", "vendor/nested"]);
    refused("vendor/nested/");
    refused("let Git ignore that folder");

    // Added like a file, which Git allows with a warning.
    let commit = [
        "-C",
        "vendor/nested",
        "-c",
        "user.name=a",
        "-c",
        "user.email=a@example.com",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "a",
    ];
    client.git(&commit);
    client.git(&["-c", "advice.addEmbeddedRepo=false", "add", "vendor/nested"]);
    refused("vendor/nested");

    client.git(&["rm", "-q", "-f", "--cached", "vendor/nested"]);
    fs::remove_dir_all(client.root().join("vendor")).unwrap();
    client.write(".gitmodules", "");
    refused("submodules");
}

#[test]
fn unreachable_server_does_not_build_locally() {
    let client = Client::new("unreachable");
    client.serve_with("exit 255");
    let built = client.remote(&["build"]);
    assert_eq!(built.code, Some(1), "{}", built.log);
    assert!(built.log.contains(HOST), "{}", built.log);
    assert!(!client.root().join("target").join(&client.target).exists());
    assert!(!client.root().join("target/debug").exists());

    let ran = client.remote(&["run", "--run-there", "-p", "app"]);
    assert_eq!(ran.code, Some(1), "{}", ran.log);
    assert!(
        ran.log.contains("connection to builder failed"),
        "{}",
        ran.log
    );
}

#[test]
fn a_build_in_a_member_builds_that_member() {
    let client = Client::new("member");
    let in_app = |args: &[&str]| {
        let ran = ran(client
            .speedup()
            .args(args)
            .current_dir(client.root().join("app"))
            .env("CARGO_SPEEDUP_REMOTE", HOST));
        assert_eq!(ran.code, Some(0), "{}", ran.log);
        ran
    };
    let checked = in_app(&["check"]);
    assert!(checked.log.contains("Checking app"), "{}", checked.log);
    assert!(!checked.log.contains("Checking other"), "{}", checked.log);
    assert!(!client.product("").exists());

    // The same platform on both sides: the program is linked there.
    in_app(&["build"]);
    assert_eq!(output_of(&client.product("app")), "7\n");
    assert!(!client.product("other").exists());
    let capture = client.root().join("target/cargo-speedup-remote/capture");
    assert!(!capture.exists());

    let sent = client.commands();
    in_app(&["build", "--remote="]);
    assert_eq!(client.commands(), sent, "an empty name means this machine");
    assert!(client.root().join("target/debug/app").is_file());
}

/// How we print a command of Rust that the user can run on the build machine.
fn install_line(command: &str) -> String {
    format!("ssh {HOST} 'env PATH=\"$HOME/.cargo/bin:$PATH\" {command}'\n")
}

/// rustup changes the PATH only for shells that a person uses.
#[test]
fn printed_commands_run_when_rust_is_only_in_its_own_folder() {
    let client = Client::new("printed-commands");
    let programs = client.server_home().join(".cargo/bin");
    let run_printed_line = |log: &str| {
        let line = log.lines().map(str::trim).find(|l| l.starts_with("ssh "));
        let line = line.unwrap_or_else(|| panic!("no command in {log}"));
        let ran = ran(client.command("sh").args(["-c", line]));
        assert_eq!(ran.code, Some(0), "{line}: {}", ran.log);
        ran.stdout
    };
    let serve_with_path = |path: &str| {
        client.serve_with(&format!(
            "cd '{0}' && HOME='{0}' PATH='{path}' exec sh -c \"$*\"",
            client.server_home().display()
        ));
    };

    serve_with_path("/usr/bin:/bin");
    fs::remove_file(programs.join("cargo-speedup")).unwrap();
    write_script(&programs.join("cargo"), "echo \"cargo $*\"\n");
    let built = client.remote(&["build"]);
    let printed = run_printed_line(&built.log);
    assert!(printed.starts_with("cargo install --locked --git "));
    fs::remove_file(programs.join("cargo")).unwrap();

    serve_with_path(&format!("{}/bin:/usr/bin:/bin", rustc_sysroot()));
    let real = env!("CARGO_BIN_EXE_cargo-speedup");
    write_script(
        &programs.join("cargo-speedup"),
        &format!("'{real}' \"$@\" | sed 's/\"has_target\":true/\"has_target\":false/'\n"),
    );
    write_script(&programs.join("rustup"), "echo \"rustup $*\"; pwd\n");
    // The folder decides which toolchain gets the target.
    client.write("it's here/note", "");
    let built = ran(client
        .speedup()
        .args(["build", "--remote", HOST])
        .current_dir(client.root().join("it's here")));
    let printed = run_printed_line(&built.log);
    let expected = format!("rustup target add {}\n", client.target);
    assert!(printed.starts_with(&expected), "{printed}");
    assert!(printed.ends_with("/src/it's here\n"), "{printed}");
}

#[test]
fn the_release_is_asked_for_when_the_default_rust_differs() {
    let client = Client::new("toolchain");
    let rustc = client.server_home().join(".cargo/bin/rustc");
    let sysroot = rustc_sysroot();
    let real = format!("exec '{sysroot}/bin/rustc' \"$@\"");
    let old = "echo 'release: 1.0.0'; echo 'commit-hash: old'";
    let release = rustc_field("release: ");
    write_script(
        &rustc,
        &format!("if [ \"$RUSTUP_TOOLCHAIN\" = '{release}' ]; then {real}; fi\n{old}\n"),
    );
    client.build(&[]);
    assert_eq!(output_of(&client.product("app")), "7\n");
    let commands = client.commands();
    let ours = commands.lines().filter(|c| c.contains(" cargo-speedup "));
    assert!(ours.clone().count() >= 3, "{commands}");
    for command in ours {
        assert!(command.contains("RUSTUP_AUTO_INSTALL=0"), "{command}");
    }

    write_script(&rustc, old);
    let built = client.remote(&["build"]);
    assert_eq!(built.code, Some(1), "{}", built.log);
    let install = install_line(&format!(
        "rustup toolchain install {release} --profile minimal -t {}",
        client.target
    ));
    assert!(built.log.contains(&install), "{}", built.log);
}

#[test]
fn a_server_that_cannot_build_is_reported() {
    let client = Client::new("server-state");
    let speedup = client.server_home().join(".cargo/bin/cargo-speedup");
    let answer = |change: (&str, Json)| {
        let mut answer = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "host": client.target,
            "release": rustc_field("release: "),
            "commit": rustc_field("commit-hash: "),
            "has_target": true,
            "has_cc": true,
        });
        let (field, value) = change;
        answer[field] = value;
        write_script(&speedup, &format!("echo '{answer}'\n"));
        let built = client.remote(&["build"]);
        assert_eq!(built.code, Some(1), "{}", built.log);
        built.log
    };
    let log = answer(("version", "0.0.1".into()));
    assert!(log.contains("0.0.1"), "{log}");
    let install = install_line(&format!(
        "cargo install --locked --git {} --tag v{}",
        env!("CARGO_PKG_REPOSITORY"),
        env!("CARGO_PKG_VERSION")
    ));
    assert!(log.contains(&install), "{log}");
    let log = answer(("has_target", false.into()));
    assert!(log.contains("rustup target add"), "{log}");
    let log = answer(("has_cc", false.into()));
    assert!(log.contains("`cc`"), "{log}");
    assert!(log.contains("apt install build-essential"), "{log}");
    assert!(!client.commands().contains("remote-build"));

    fs::remove_file(&speedup).unwrap();
    let hidden = "PATH=/usr/bin:/bin";
    client.serve_with(&format!(
        "cd '{0}' && HOME='{0}' {hidden} exec sh -c \"$*\"",
        client.server_home().display()
    ));
    let built = client.remote(&["build"]);
    assert_eq!(built.code, Some(1), "{}", built.log);
    assert!(built.log.contains("not installed"), "{}", built.log);
    assert!(built.log.contains(&install), "{}", built.log);

    write_script(&client.dir.join("bin/rsync"), "exit 12\n");
    let built = client.remote(&["build"]);
    assert_eq!(built.code, Some(1), "{}", built.log);
    assert!(!built.log.contains("apt install"), "{}", built.log);
    write_script(&client.dir.join("bin/rsync"), "exit 127\n");
    let built = client.remote(&["build"]);
    assert_eq!(built.code, Some(1), "{}", built.log);
    assert!(built.log.contains("apt install rsync"), "{}", built.log);
}

#[test]
fn unsupported_requests_do_not_reach_the_server() {
    let client = Client::new("unsupported");
    for args in [
        &["test", "--doc"][..],
        &["run", "-qr"],
        &["build", "--run-there"],
        &["check", "--run-there"],
        &["run", "--run-there", "--link", "there"],
        &["run", "--run-there", "--release"],
        &["build", "--release"],
        &["build", "--profile=release"],
        &["check", "--target", "x"],
    ] {
        let ran = client.remote(args);
        assert_eq!(ran.code, Some(1), "{args:?}: {}", ran.log);
        assert!(ran.log.contains("not supported"), "{args:?}: {}", ran.log);
    }
    assert_eq!(client.commands(), "");
}

#[test]
fn help_is_that_of_the_cargo_command() {
    let client = Client::new("help");
    for (args, usage) in [
        (&["run", "--help"][..], "Usage: cargo run"),
        (&["run", "--run-there", "-qh"], "Usage: cargo run"),
        (&["test", "name", "-h"], "Usage: cargo test"),
        (&["build", "--release", "--help"], "Usage: cargo build"),
    ] {
        let help = client.remote(args);
        assert_eq!(help.code, Some(0), "{args:?}: {}", help.log);
        assert!(help.stdout.contains(usage), "{args:?}: {}", help.stdout);
    }
    assert_eq!(client.commands(), "");
    // The program has a help of its own.
    let run = client.remote(&["run", "-p", "app", "--", "--help"]);
    assert_eq!(run.stdout, "7\n", "{}", run.log);
}

const PRINTS_ITS_HOME_AND_INPUT: &str = r#"fn main() {
    println!("home {}", std::env::var("HOME").unwrap());
    for arg in std::env::args().skip(1) {
        println!("arg [{arg}]");
    }
    let input = std::io::read_to_string(std::io::stdin()).unwrap();
    println!("input [{input}]");
    std::process::exit(7);
}
#[test]
fn prints_its_home() {
    println!("test home {}", std::env::var("HOME").unwrap());
}
"#;

#[test]
fn run_there_runs_on_the_server() {
    let client = Client::new("run-there");
    client.write("app/src/main.rs", PRINTS_ITS_HOME_AND_INPUT);
    fs::write(client.dir.join("input"), "typed").unwrap();
    let args = [
        "--run-there",
        "-p",
        "app",
        "--",
        "a b",
        "it's",
        "$(exit 9)",
        "",
    ];
    let ran = ran(client
        .speedup()
        .args(["run", "--remote", HOST])
        .args(args)
        .stdin(fs::File::open(client.dir.join("input")).unwrap()));
    assert_eq!(ran.code, Some(7), "{}", ran.log);
    let home = client.server_home();
    assert_eq!(
        ran.stdout,
        format!(
            "home {}\narg [a b]\narg [it's]\narg [$(exit 9)]\narg []\ninput [typed]\n",
            home.display()
        )
    );
    assert!(!client.root().join("target").join(&client.target).exists());
    assert!(!client.root().join("target/debug").exists());
    // Cargo's output stays out of the source there, and apart from cross builds.
    let source = client.server_source();
    assert!(!source.join("target").exists());
    assert!(
        source
            .with_file_name("target-there")
            .join("debug/app")
            .is_file()
    );
    assert!(!source.with_file_name("target").exists());
}

/// `ssh` also returns 255 when a signal, like the one of Ctrl-C, ends the
/// command there.
#[test]
fn a_program_that_ends_with_255_there_is_not_a_failed_connection() {
    let client = Client::new("exit-255");
    client.write(
        "app/src/main.rs",
        "fn main() { std::process::exit(255); }\n",
    );
    let ran = client.remote(&["run", "--run-there", "-p", "app"]);
    assert_eq!(ran.code, Some(255), "{}", ran.log);
    let both = "the program on builder was stopped or exited with 255, \
                or the SSH connection was lost";
    assert!(ran.log.contains(both), "{}", ran.log);
    assert!(!ran.log.contains("failed"), "{}", ran.log);
}

#[test]
fn test_with_run_there_runs_all_tests_on_the_server() {
    let client = Client::new("test-there");
    client.write("app/src/main.rs", PRINTS_ITS_HOME_AND_INPUT);
    client.write(
        "low/src/lib.rs",
        "/// ```\n/// assert_eq!(low::low(), 7);\n/// ```\npub fn low() -> u32 { 7 }\n",
    );
    let tested = client.remote(&["test", "--run-there", "--", "--nocapture"]);
    assert_eq!(tested.code, Some(0), "{}", tested.log);
    let home = format!("test home {}", client.server_home().display());
    assert!(tested.stdout.contains(&home), "{}", tested.stdout);
    assert!(tested.log.contains("Doc-tests low"), "{}", tested.log);
    assert!(!tested.log.contains("doc tests"), "{}", tested.log);

    client.write(
        "low/src/lib.rs",
        "pub fn low() -> u32 { 8 }\n#[test] fn fails() { panic!() }\n",
    );
    let failed = client.remote(&["test", "--run-there", "-p", "low"]);
    assert_eq!(failed.code, Some(101), "{}", failed.log);
}

#[test]
fn a_second_build_of_the_checkout_waits() {
    let client = Client::new("lock");
    client.build(&["--link", "here"]);
    let sent = client.commands();
    let lock = client.root().join("target/cargo-speedup-remote/lock");
    let held = fs::File::open(&lock).unwrap();
    held.lock().unwrap();

    let mut second = client
        .speedup()
        .args(["build", "--link", "here", "--remote", HOST])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = std::io::BufReader::new(second.stderr.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut log, &mut line).unwrap();
    assert!(line.contains("waiting"), "{line}");
    assert_eq!(client.commands(), sent);
    held.unlock().unwrap();
    std::io::Read::read_to_string(&mut log, &mut line).unwrap();
    assert!(second.wait().unwrap().success(), "{line}");
    assert!(client.commands().len() > sent.len());
}

#[test]
fn a_file_that_becomes_ignored_is_removed_from_the_server() {
    let client = Client::new("becomes-ignored");
    client.write("low/src/gen.rs", "pub const N: u32 = 1;\n");
    client.write(
        "low/src/lib.rs",
        "mod gen;\npub fn low() -> u32 { gen::N }\n",
    );
    client.build(&["--link", "here"]);
    assert_eq!(output_of(&client.product("app")), "1\n");
    let source = client.server_source();

    // This one is cut off when the files are there, but the client does not
    // know it.
    client.write("late/.env", "secret");
    let rsync = client.dir.join("bin/rsync");
    let real = path_of("rsync");
    write_script(&rsync, &format!("'{real}' \"$@\"\nexit 12\n"));
    assert_eq!(client.remote(&["build"]).code, Some(1));
    fs::remove_file(rsync).unwrap();
    assert!(source.join("late/.env").exists());

    client.write("Cargo.lock", "version = 4\n");
    client.write(".gitignore", "/target\ngen.rs\n.env\nCargo.lock\n");
    client.write("low/src/gen.rs", "pub const N: u32 = 2;\n");
    let built = client.remote(&["build", "--link", "here"]);
    assert_eq!(built.code, Some(101), "{}", built.log);
    assert!(built.log.contains("gen.rs"), "{}", built.log);
    let unsent = "not sent to the build machine: Cargo.lock";
    assert!(built.log.contains(unsent), "{}", built.log);
    assert!(!source.join("low/src/gen.rs").exists());
    assert!(!source.join("late").exists(), "nor an empty folder");
}

#[test]
fn files_made_on_the_server_survive_the_next_build() {
    let client = Client::new("generated");
    client.write(".gitignore", "/target\n/app/made.rs\n");
    client.write(
        "app/build.rs",
        "fn main() { println!(\"cargo:rerun-if-changed=build.rs\"); \
         std::fs::write(\"made.rs\", \"5\").unwrap(); }\n",
    );
    let main = |greeting: &str| {
        let text =
            format!("fn main() {{ println!(\"{greeting} {{}}\", include!(\"../made.rs\")); }}\n");
        client.write("app/src/main.rs", &text);
    };
    main("a");
    client.build(&["--link", "here"]);
    assert_eq!(output_of(&client.product("app")), "a 5\n");
    main("b");
    client.build(&["--link", "here"]);
    assert_eq!(output_of(&client.product("app")), "b 5\n");
    assert!(client.server_source().join("app/made.rs").exists());
}

#[test]
fn nothing_outside_the_source_is_removed() {
    let client = Client::new("outside");
    client.build(&[]);
    let source = client.server_source();
    let outside = client.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("kept"), "").unwrap();
    fs::write(source.join("gone"), "").unwrap();
    std::os::unix::fs::symlink(&outside, source.join("link")).unwrap();
    let names = client.dir.join("names");
    fs::write(
        &names,
        "link/kept\0../../../../../outside/kept\0missing/x\0gone\0",
    )
    .unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_cargo-speedup"))
        .args(["remote-forget", "--dir"])
        .arg(source.parent().unwrap())
        .stdin(fs::File::open(names).unwrap())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(outside.join("kept").exists());
    assert!(!source.join("gone").exists());
}

#[test]
fn two_workspaces_of_one_checkout_do_not_build_at_once() {
    use std::io::{BufRead, Read};
    let client = Client::new("workspaces");
    client.write(".gitignore", "target\n");
    client.write(
        "second/Cargo.toml",
        "[package]\nname = \"second\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
    );
    client.write("second/src/main.rs", "fn main() {}\n");
    let (building, go) = (client.dir.join("building"), client.dir.join("go"));
    client.serve_with(&format!(
        "case \"$*\" in *remote-build*) touch '{1}'; tries=0\n\
         while [ ! -e '{2}' ] && [ $tries -lt 200 ]; do sleep 0.1; tries=$((tries + 1)); done;; esac\n\
         cd '{0}' && HOME='{0}' exec sh -c \"$*\"",
        client.server_home().display(),
        building.display(),
        go.display()
    ));
    let start = |folder: &str| {
        client
            .speedup()
            .current_dir(client.root().join(folder))
            .args(["build", "--remote", HOST])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut first = start("");
    while !building.exists() {
        assert!(first.try_wait().unwrap().is_none(), "the first build ended");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let sent = client.commands();
    let mut second = start("second");
    let mut log = std::io::BufReader::new(second.stderr.take().unwrap());
    let mut text = String::new();
    log.read_line(&mut text).unwrap();
    let sent_meanwhile = client.commands();
    fs::write(go, "").unwrap();
    log.read_to_string(&mut text).unwrap();
    assert!(first.wait_with_output().unwrap().status.success());
    assert!(second.wait().unwrap().success(), "{text}");
    assert!(text.contains("waiting"), "{text}");
    assert_eq!(sent_meanwhile, sent);
}

#[test]
fn a_file_outside_a_sparse_checkout_is_removed_from_the_server() {
    let client = Client::new("sparse");
    client.write("low/src/gen.rs", "pub const N: u32 = 1;\n");
    client.write(
        "low/src/lib.rs",
        "mod gen;\npub fn low() -> u32 { gen::N }\n",
    );
    client.git(&["add", "."]);
    let commit = ["commit", "-q", "-m", "a"];
    let author = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
    client.git(&[&author[..], &commit].concat());
    client.build(&[]);
    client.git(&["sparse-checkout", "set", "--no-cone", "/*", "!gen.rs"]);
    assert!(!client.root().join("low/src/gen.rs").exists());

    let built = client.remote(&["build"]);
    assert_eq!(built.code, Some(101), "{}", built.log);
    assert!(built.log.contains("gen.rs"), "{}", built.log);
}

#[test]
fn a_folder_can_become_a_file() {
    let client = Client::new("folder");
    client.write("data/x", "");
    client.git(&["add", "."]);
    client.build(&[]);
    let source = client.server_source();
    fs::write(source.join("data/made"), "by a build script").unwrap();

    fs::remove_dir_all(client.root().join("data")).unwrap();
    client.write("data", "a file");
    client.build(&[]);
    assert_eq!(fs::read_to_string(source.join("data")).unwrap(), "a file");
}

#[test]
fn a_folder_can_become_a_symlink() {
    let client = Client::new("symlink");
    client.write("list/x", "");
    client.write("other_list/x", "");
    client.git(&["add", "."]);
    client.build(&[]);
    let source = client.server_source();

    fs::remove_dir_all(client.root().join("list")).unwrap();
    std::os::unix::fs::symlink("other_list", client.root().join("list")).unwrap();
    client.build(&[]);
    assert!(source.join("list").is_symlink());
    assert!(source.join("other_list/x").is_file());
}

#[test]
fn an_empty_list_of_sent_files_starts_over() {
    let client = Client::new("empty-list");
    client.write("low/src/old.rs", "");
    client.build(&[]);
    let state = client.root().join(".git/cargo-speedup");
    let files = fs::read_dir(state).unwrap().map(|f| f.unwrap().path());
    let is_list = |file: &PathBuf| !file.ends_with("lock") && !file.ends_with("id");
    let lists: Vec<_> = files.filter(is_list).collect();
    assert_eq!(lists.len(), 1, "{lists:?}");
    fs::write(&lists[0], "").unwrap();

    fs::remove_file(client.root().join("low/src/old.rs")).unwrap();
    client.build(&[]);
    assert!(!client.server_source().join("low/src/old.rs").exists());
}

/// Another machine may use the same path and the same account on the server.
#[test]
fn another_checkout_at_the_same_path_has_its_own_folder_on_the_server() {
    let client = Client::new("same-path");
    client.write("app/src/bin/only_a.rs", "fn main() {}\n");
    client.build(&[]);
    let id = client.root().join(".git/cargo-speedup/id");
    let first_id = fs::read_to_string(&id).unwrap();
    client.build(&[]);
    assert_eq!(fs::read_to_string(&id).unwrap(), first_id);
    let first = client.server_source();

    // What the other machine has: the same path, and nothing of ours.
    fs::remove_dir_all(client.root().join(".git/cargo-speedup")).unwrap();
    fs::remove_dir_all(client.root().join("target")).unwrap();
    fs::remove_file(client.root().join("app/src/bin/only_a.rs")).unwrap();
    client.build(&[]);
    assert!(!client.product("only_a").exists());
    assert!(first.join("app/src/bin/only_a.rs").exists());
    let projects = first.parent().unwrap().parent().unwrap();
    assert_eq!(fs::read_dir(projects).unwrap().count(), 2);

    // As after a crash of the machine.
    fs::write(&id, "").unwrap();
    client.build(&[]);
    assert_eq!(fs::read_to_string(&id).unwrap().len(), first_id.len());
}

/// The scenario of the same name in `build.rs`, with the link made here.
#[test]
fn a_generic_instance_that_disappears_is_recovered_remotely() {
    recovers_from_missing_symbols("instance", &["build"]);
}

#[test]
fn run_recovers_from_missing_symbols() {
    let run = recovers_from_missing_symbols("instance-run", &["run", "-p", "app"]);
    assert_eq!(run.stdout, "<3>\n");
}

/// Uses `command` for the builds, the second of which needs the recovery.
fn recovers_from_missing_symbols(name: &str, command: &[&str]) -> Ran {
    let client = Client::new(name);
    let generic = "pub struct G<T>(pub T);\nimpl<T: std::fmt::Debug> G<T> { pub fn show(&self) \
                   -> String { format!(\"<{:?}>\", self.0) } }\n";
    let part = |body: &str| format!("{generic}pub fn part() -> String {{ {body} }}\n");
    client.write("low/src/lib.rs", "pub mod part;\n");
    client.write("low/src/part.rs", &part("G(1u16).show()"));
    client.write(
        "mid/src/lib.rs",
        "pub fn mid() -> String { low::part::G(3u16).show() }\n",
    );
    // Speaks another language when nobody asks for English.
    write_script(
        &client.dir.join("bin/cc"),
        &format!(
            "if [ \"$LC_ALL\" = C ]; then exec '{0}' \"$@\"; fi\n\
             '{0}' \"$@\" 2> /dev/null && exit\n\
             echo 'cc: nicht definierter Verweis' >&2; exit 1\n",
            path_of("cc")
        ),
    );
    let command = [command, &["--link", "here"]].concat();
    let first = client.remote(&command);
    assert_eq!(first.code, Some(0), "{}", first.log);

    client.write("low/src/part.rs", &part("String::new()"));
    let second = client.remote(&command);
    assert_eq!(second.code, Some(0), "{}", second.log);
    assert!(second.log.contains("retrying"), "{}", second.log);
    assert_eq!(
        output_of(&client.product("app")),
        client.output_of_a_local_build()
    );
    second
}

#[test]
fn a_symbol_that_stays_missing_is_reported_after_one_retry() {
    let client = Client::new("missing-symbol");
    client.write(
        "app/src/main.rs",
        "extern \"C\" { fn nowhere_to_be_found(); }\n\
         fn main() { unsafe { nowhere_to_be_found() } }\n",
    );
    let ran = client.remote(&["build", "--link", "here"]);
    assert_eq!(ran.code, Some(1), "{}", ran.log);
    assert_eq!(ran.log.matches("retrying").count(), 1, "{}", ran.log);
    assert!(ran.log.contains("nowhere_to_be_found"), "{}", ran.log);
}

#[test]
fn run_passes_arguments_and_the_exit_code() {
    let client = Client::new("run");
    client.write(
        "app/src/main.rs",
        "fn main() {\n\
         let args: Vec<_> = std::env::args().skip(1).collect();\n\
         let input = std::io::read_to_string(std::io::stdin()).unwrap();\n\
         let folder = std::env::current_dir().unwrap();\n\
         let package = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n\
         println!(\"{args:?} {input} {} {package}\", folder.display());\n\
         std::process::exit(3) }\n",
    );
    let input = client.dir.join("input");
    fs::write(&input, "typed").unwrap();
    let root = client.root().canonicalize().unwrap();
    for link in ["here", "there"] {
        let run = ran(client
            .speedup()
            .args(["run", "-p", "app", "--link", link, "--", "a", "b c"])
            .current_dir(client.root().join("low"))
            .env("CARGO_SPEEDUP_REMOTE", HOST)
            .stdin(fs::File::open(&input).unwrap()));
        assert_eq!(run.code, Some(3), "{}", run.log);
        let expected = format!(
            "[\"a\", \"b c\"] typed {} {}\n",
            root.join("low").display(),
            root.join("app").display()
        );
        assert_eq!(run.stdout, expected);
    }

    client.write("app/src/main.rs", "fn main() { std::process::abort() }\n");
    let killed = client.remote(&["run", "-p", "app"]);
    assert_eq!(killed.code, Some(1), "{}", killed.log);
}

#[test]
fn run_asks_for_a_name_when_there_are_two_programs() {
    let client = Client::new("run-two");
    client.write(
        "app/src/bin/extra.rs",
        "fn main() { println!(\"extra\"); }\n",
    );
    client.write(
        "app/examples/shown.rs",
        "fn main() { println!(\"shown\"); }\n",
    );
    let refused = |package: &str, why: &[&str]| {
        let run = client.remote(&["run", "--link", "here", "-p", package]);
        assert_eq!(run.code, Some(1), "{}", run.log);
        for part in why {
            assert!(run.log.contains(part), "{part}: {}", run.log);
        }
    };
    refused("app", &["app, extra", "--bin"]);
    refused("low", &["no program to run"]);
    assert_eq!(client.commands(), "", "known before building");
    // Which packages this means is for Cargo to say.
    refused("ap*", &["app", "extra", "--bin"]);
    assert!(client.commands().contains("remote-build"));
    assert!(!client.product("app").exists());

    let printed = |args: &[&str]| {
        let run = client.remote(&[&["run", "--link", "here", "-p", "app"], args].concat());
        assert_eq!(run.code, Some(0), "{}", run.log);
        run.stdout
    };
    assert_eq!(printed(&["--example", "shown"]), "shown\n");
    assert_eq!(printed(&["--bin", "app"]), "7\n");
    assert!(!client.product("extra").exists(), "only one is linked");

    let manifest = fs::read_to_string(client.root().join("app/Cargo.toml")).unwrap();
    let with_default = manifest.replace("edition", "default-run = \"extra\"\nedition");
    client.write("app/Cargo.toml", &with_default);
    // As with Cargo, the other program is not even compiled.
    client.write("app/src/main.rs", "fn main() { missing() }\n");
    assert_eq!(printed(&[]), "extra\n");
}

#[test]
fn run_names_the_features_that_the_only_program_needs() {
    let client = Client::new("required-features");
    let manifest = fs::read_to_string(client.root().join("other/Cargo.toml")).unwrap();
    client.write(
        "other/Cargo.toml",
        &format!(
            "{manifest}[features]\nx = []\n\
             [[bin]]\nname = \"other\"\npath = \"src/main.rs\"\nrequired-features = [\"x\"]\n"
        ),
    );
    let run = client.remote(&["run", "-p", "other"]);
    assert_eq!(run.code, Some(101), "{}", run.log);
    assert!(
        run.log.contains("requires the features: `x`"),
        "{}",
        run.log
    );
    let run = client.remote(&["run", "-p", "other", "--features", "x"]);
    assert_eq!(run.code, Some(0), "{}", run.log);
}

#[test]
fn a_failing_test_fails_the_command() {
    let client = Client::new("failing-test");
    client.write(
        "app/tests/a.rs",
        "#[test] fn fails() { println!(\"shown\"); panic!() }\n#[test] fn passes() {}\n",
    );
    client.write("app/tests/b.rs", "#[test] fn later() {}\n");
    let test = |args: &[&str]| client.remote(&[&["test", "-p", "app"], args].concat());

    let stopped = test(&["--link", "here"]);
    assert_eq!(stopped.code, Some(101), "{}", stopped.log);
    assert!(stopped.stdout.contains("fails ... FAILED"));
    let error = stopped.log.lines().find(|l| l.starts_with("error: "));
    assert!(error.unwrap().contains("/a-"), "{}", stopped.log);
    assert!(!stopped.stdout.contains("later"), "{}", stopped.stdout);
    assert!(!client.product("app").exists(), "only tests are linked");

    let all = test(&["--no-fail-fast"]);
    assert_eq!(all.code, Some(101), "{}", all.log);
    assert!(all.stdout.contains("later ... ok"), "{}", all.stdout);
    let doc_tests = all.log.lines().filter(|l| l.contains("doc tests"));
    assert_eq!(doc_tests.count(), 1, "{}", all.log);

    // The name of a test goes to each program, and so does what follows `--`.
    let one = test(&["passes", "--", "--nocapture"]);
    assert_eq!(one.code, Some(0), "{}", one.log);
    assert!(one.stdout.contains("passes ... ok"), "{}", one.stdout);
    assert!(!one.stdout.contains("fails ..."), "{}", one.stdout);
    assert!(!one.stdout.contains("later ..."), "{}", one.stdout);
    let uncaptured = test(&["fails", "--", "--nocapture"]);
    assert_eq!(uncaptured.code, Some(101), "{}", uncaptured.log);
    assert!(uncaptured.stdout.contains("shown"));
}

#[test]
fn no_run_links_the_tests_and_runs_nothing() {
    let client = Client::new("no-run");
    client.write("app/tests/a.rs", "#[test] fn fails() { panic!() }\n");
    let args = ["test", "-p", "app", "--test", "a", "--no-run"];
    let test = client.remote(&[&args[..], &["--link", "here"]].concat());
    assert_eq!(test.code, Some(0), "{}", test.log);
    assert_eq!(test.stdout, "");
    let built = test.log.lines().find_map(|l| l.split_once(" built "));
    let (_, program) = built.expect(&test.log);
    let run = ran(&mut Command::new(program));
    assert_eq!(run.code, Some(101), "{}", run.log);
}

#[test]
fn tests_run_in_the_folder_of_their_package() {
    let client = Client::new("test-folder");
    // Not sent, so it can only be found on this machine.
    client.write(".gitignore", "/target\n/low/data\n");
    client.write("low/data", "here");
    client.write(
        "low/tests/reads.rs",
        "#[test] fn reads() {\n\
         assert_eq!(std::fs::read_to_string(\"data\").unwrap(), \"here\");\n\
         let package = std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap();\n\
         assert_eq!(std::env::current_dir().unwrap(), std::path::PathBuf::from(package)); }\n",
    );
    let test = client.remote(&["test", "--link", "here"]);
    assert_eq!(test.code, Some(0), "{}{}", test.stdout, test.log);
    assert!(test.stdout.contains("reads ... ok"), "{}", test.stdout);
}

#[test]
fn a_build_does_not_wait_for_a_program_that_runs() {
    let client = Client::new("running");
    let (running, go) = (client.dir.join("running"), client.dir.join("go"));
    client.write(
        "app/src/main.rs",
        &format!(
            "fn main() {{ std::fs::write({running:?}, \"\").unwrap();\n\
             for _ in 0..1200 {{ if std::path::Path::new({go:?}).exists() {{ return }}\n\
             std::thread::sleep(std::time::Duration::from_millis(100)); }}\n\
             std::process::exit(9) }}\n"
        ),
    );
    let mut first = client
        .speedup()
        .args(["run", "-p", "app", "--link", "here", "--remote", HOST])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    while !running.exists() {
        assert!(first.try_wait().unwrap().is_none(), "the program ended");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    client.write("app/src/main.rs", "fn main() { println!(\"new\"); }\n");
    let second = client.build(&["--link", "here"]);
    assert!(!second.log.contains("waiting"), "{}", second.log);
    assert_eq!(output_of(&client.product("app")), "new\n");
    assert!(first.try_wait().unwrap().is_none(), "it still runs");
    fs::write(go, "").unwrap();
    assert!(first.wait().unwrap().success());
}

#[test]
fn tests_of_a_proc_macro_run_only_on_the_same_platform() {
    let client = Client::new("macro-tests");
    client.write(
        "mid/Cargo.toml",
        "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
         [lib]\nproc-macro = true\n",
    );
    client.write("mid/src/lib.rs", "#[test] fn in_the_macro() {}\n");
    client.write("mid/tests/user.rs", "#[test] fn beside_the_macro() {}\n");
    let test = |options: &[&str]| {
        let test = client.remote(&[&["test", "-p", "mid"], options].concat());
        assert_eq!(test.code, Some(0), "{}", test.log);
        assert!(test.stdout.contains("beside_the_macro ... ok"));
        test
    };
    for link in ["here", "there"] {
        let same = test(&["--link", link]);
        assert!(same.stdout.contains("in_the_macro ... ok"), "{}", same.log);
        assert!(!same.log.contains("were not run"), "{}", same.log);
    }

    let real = env!("CARGO_BIN_EXE_cargo-speedup");
    write_script(
        &client.server_home().join(".cargo/bin/cargo-speedup"),
        &format!(
            "if [ \"$1\" = remote-check ]; then\n\
             '{real}' \"$@\" | sed 's/\"host\":\"[^\"]*\"/\"host\":\"another\"/'\n\
             else exec '{real}' \"$@\"; fi\n"
        ),
    );
    let other = test(&[]);
    assert!(!other.stdout.contains("in_the_macro"), "{}", other.stdout);
    let not_run = other
        .log
        .lines()
        .filter(|l| l.contains("were not run: mid"));
    assert_eq!(not_run.count(), 1, "{}", other.log);
}

/// Lets `rustc` in this folder name another platform as its own.
fn write_rustc_of(platform: &str, folder: &Path) {
    let real = format!("'{}/bin/rustc'", rustc_sysroot());
    write_script(
        &folder.join("rustc"),
        &format!(
            "if [ \"$*\" = -vV ]; then {real} -vV | sed 's/^host: .*/host: {platform}/'\n\
             else exec {real} \"$@\"; fi\n"
        ),
    );
}

#[test]
fn link_there_is_only_for_mac_programs_on_another_platform() {
    let client = Client::new("zig-for-linux");
    write_rustc_of("x86_64-unknown-linux-gnu", &client.dir.join("bin"));
    let answer = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "host": "another",
        "release": rustc_field("release: "),
        "commit": rustc_field("commit-hash: "),
        // No reason to ask for it: it would not help.
        "has_target": false,
        "has_cc": true,
    });
    write_script(
        &client.server_home().join(".cargo/bin/cargo-speedup"),
        &format!("echo '{answer}'\n"),
    );
    let built = client.remote(&["build", "--link", "there"]);
    assert_eq!(built.code, Some(1), "{}", built.log);
    assert!(
        built.log.contains("only for macOS programs"),
        "{}",
        built.log
    );
    assert!(!client.commands().contains("remote-build"));
}

/// A Mac client and a build machine that says it is a Linux one. `link` is what
/// `cargo-zigbuild` does there for a link, after it has written down its arguments.
#[cfg(target_os = "macos")]
fn client_with_zig(name: &str, link: &str) -> Client {
    let client = Client::new(name);
    let programs = client.server_home().join(".cargo/bin");
    write_rustc_of("x86_64-unknown-linux-gnu", &programs);
    write_script(
        &programs.join("cargo-zigbuild"),
        &format!(
            "echo \"$*\" >> '{}'\n\
             [ \"$1\" = zig ] && [ \"$3\" = -- ] || exit 9\n\
             tool=$2; shift 3\n\
             if [ \"$1\" = -target ]; then shift 2; fi\n\
             case \"$tool $*\" in *' -o '*) {link};; esac\n\
             exec \"$tool\" \"$@\"\n",
            client.dir.join("zig").display()
        ),
    );
    client
}

/// Lets `app` print what C code returns as well.
#[cfg(target_os = "macos")]
fn write_c_project(client: &Client) {
    client.write("app/src/seven.c", "int seven(void) { return 7; }\n");
    client.write(
        "app/build.rs",
        r#"use std::process::Command;
fn main() {
    let target = std::env::var("TARGET").unwrap().replace('-', "_");
    let tool = |name: &str| {
        let own = match name { "CC" => "cc", "CXX" => "c++", _ => "ar" };
        let set = std::env::var_os(format!("{name}_{target}"));
        Command::new(set.unwrap_or(own.into()))
    };
    let out = std::env::var("OUT_DIR").unwrap();
    for compiler in ["CC", "CXX"] {
        let object = format!("{out}/{compiler}.o");
        let done = tool(compiler).args(["-c", "src/seven.c", "-o", &object]).status();
        assert!(done.unwrap().success());
    }
    let (archive, object) = (format!("{out}/libseven.a"), format!("{out}/CC.o"));
    assert!(tool("AR").args(["crs", &archive, &object]).status().unwrap().success());
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static=seven");
}
"#,
    );
    client.write(
        "app/src/main.rs",
        "extern \"C\" { fn seven() -> i32; }\n\
         fn main() { println!(\"{} {}\", mid::mid(), unsafe { seven() }); }\n\
         #[test] fn passes() {}\n",
    );
}

/// Programs that use the library look for it at the path that is in it.
#[cfg(target_os = "macos")]
#[test]
fn a_library_linked_here_names_its_own_path() {
    let client = Client::new("install name, with a comma");
    let manifest = fs::read_to_string(client.root().join("other/Cargo.toml")).unwrap();
    client.write(
        "other/Cargo.toml",
        &format!("{manifest}[lib]\ncrate-type = [\"cdylib\"]\n"),
    );
    client.write("other/src/lib.rs", "");
    client.build(&["--link", "here", "-p", "other", "--lib"]);
    let library = client.product("libother.dylib");
    let named = ran(Command::new("otool").arg("-D").arg(&library));
    let library = library.canonicalize().unwrap();
    assert_eq!(
        named.stdout.lines().last(),
        library.to_str(),
        "{}",
        named.log
    );
}

#[cfg(target_os = "macos")]
#[test]
fn c_code_is_compiled_with_zig_and_linked_here() {
    let client = client_with_zig("c-code", ":");
    write_c_project(&client);
    let calls = || {
        let calls = fs::read_to_string(client.dir.join("zig")).unwrap();
        fs::remove_file(client.dir.join("zig")).unwrap();
        calls
    };

    let run = client.remote(&["run", "-p", "app"]);
    assert_eq!(run.code, Some(0), "{}", run.log);
    assert_eq!(run.stdout, "7 7\n");
    let zig = calls();
    let arch = client.target.split('-').next().unwrap();
    for tool in ["cc", "c++"] {
        let start = format!("zig {tool} -- -target {arch}-macos.");
        let call = zig.lines().find(|l| l.starts_with(&start));
        let call = call.unwrap_or_else(|| panic!("{start} in {zig}"));
        assert!(call.contains("-none -fno-sanitize=undefined -c "), "{call}");
    }
    assert!(zig.contains("zig ar -- crs "), "{zig}");
    assert_eq!(zig.lines().count(), 3, "no link and no probe: {zig}");

    let run = client.remote(&["run", "-p", "app", "--link", "there"]);
    assert_eq!(run.code, Some(0), "{}", run.log);
    assert_eq!(run.stdout, "7 7\n");
    let zig = calls();
    let is_link = |l: &&str| l.contains("-target ") && !l.contains(" -c ");
    assert_eq!(zig.lines().filter(is_link).count(), 1, "{zig}");

    client.write("app/src/seven.c", "not C\n");
    let broken = client.remote(&["build"]);
    assert_eq!(broken.code, Some(101), "{}", broken.log);
    assert!(broken.log.contains("seven.c:1"), "{}", broken.log);
    assert!(!broken.log.contains("ziglang.org"), "{}", broken.log);
}

#[cfg(target_os = "macos")]
#[test]
fn c_code_without_zig_is_reported() {
    let client = client_with_zig("c-code-without-zig", ":");
    // This machine may have the real one.
    client.serve_with(&format!(
        "cd '{0}' && HOME='{0}' PATH='{1}/bin:/usr/bin:/bin' exec sh -c \"$*\"",
        client.server_home().display(),
        rustc_sysroot()
    ));
    let zigbuild = client.server_home().join(".cargo/bin/cargo-zigbuild");
    write_c_project(&client);
    let is_explained = || {
        let built = client.remote(&["build"]);
        assert_eq!(built.code, Some(101), "{}", built.log);
        for part in [
            "C code for macOS needs",
            "cargo install --locked cargo-zigbuild",
            "https://ziglang.org/download/",
        ] {
            assert!(built.log.contains(part), "{part} in {}", built.log);
        }
    };
    write_script(&zigbuild, "echo 'Error: Failed to find zig' >&2; exit 1\n");
    is_explained();
    fs::remove_file(&zigbuild).unwrap();
    is_explained();

    let without_c = client.build(&["-p", "other"]);
    assert!(
        !without_c.log.contains("cargo-zigbuild"),
        "{}",
        without_c.log
    );
    assert!(client.product("other").is_file());
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_compiles_c_code_for_another_mac_without_zig() {
    let client = client_with_zig("c-code-on-a-mac", ":");
    let other_mac = if client.target.starts_with("aarch64") {
        "x86_64-apple-darwin"
    } else {
        "aarch64-apple-darwin"
    };
    write_rustc_of(other_mac, &client.server_home().join(".cargo/bin"));
    write_c_project(&client);
    let run = client.remote(&["run", "-p", "app"]);
    assert_eq!(run.code, Some(0), "{}", run.log);
    assert_eq!(run.stdout, "7 7\n");
    let zig = fs::read_to_string(client.dir.join("zig")).unwrap_or_default();
    assert_eq!(zig, "", "Zig was called");
}

#[cfg(target_os = "macos")]
#[test]
fn a_c_compiler_that_the_server_sets_is_used() {
    let client = client_with_zig("own-c-compiler", ":");
    write_c_project(&client);
    let own = client.dir.join("own-cc");
    write_script(&own, "exec cc \"$@\"\n");
    client.serve_with(&format!(
        "cd '{0}' && HOME='{0}' CC_{1}='{2}' exec sh -c \"$*\"",
        client.server_home().display(),
        client.target.replace('-', "_"),
        own.display()
    ));
    let zig = || fs::read_to_string(client.dir.join("zig")).unwrap();
    client.build(&["-p", "app"]);
    assert!(!zig().contains("zig cc "), "{}", zig());
    assert!(zig().contains("zig c++ "), "{}", zig());

    client.write("app/src/seven.c", "int seven(void) { return 8; }\n");
    client.build(&["-p", "app", "--link", "there"]);
    assert!(zig().contains("-c src/seven.c -o"), "{}", zig());
    let compiles_c = |l: &&str| l.starts_with("zig cc ") && l.contains(" -c ");
    assert_eq!(zig().lines().filter(compiles_c).count(), 1, "{}", zig());
}

#[cfg(target_os = "macos")]
#[test]
fn link_there_uses_zig_for_a_mac_program() {
    // Every path has a space.
    let client = client_with_zig("zig there", ":");
    write_c_project(&client);
    // Cargo gives this to rustc and to build scripts, not to us.
    client.write(
        ".cargo/config.toml",
        "[env]\nMACOSX_DEPLOYMENT_TARGET = \"12.3\"\n",
    );

    let run = client.remote(&["run", "--link", "there", "-p", "app"]);
    assert_eq!(run.code, Some(0), "{}", run.log);
    assert_eq!(run.stdout, "7 7\n");

    let zig = fs::read_to_string(client.dir.join("zig")).unwrap();
    let arch = client.target.split('-').next().unwrap();
    for tool in ["cc", "c++"] {
        let expected =
            format!("zig {tool} -- -target {arch}-macos.12.3-none -fno-sanitize=undefined ");
        assert!(zig.contains(&expected), "{expected} in {zig}");
    }
    assert!(zig.contains("zig ar -- crs "), "{zig}");
    // The build script is linked with the `cc` of the build machine.
    let for_the_mac = format!("/target/{}/debug/", client.target);
    for call in zig.lines().filter(|l| l.contains("-target ")) {
        assert!(call.contains(&for_the_mac), "{call}");
    }
    let project = client.server_source();
    assert!(!project.with_file_name("capture").exists());
    let captured_here = "target/cargo-speedup-remote/capture";
    assert!(!client.root().join(captured_here).exists());

    let test = client.remote(&["test", "--link", "there", "-p", "app"]);
    assert_eq!(test.code, Some(0), "{}", test.log);
    assert!(test.stdout.contains("passes ... ok"), "{}", test.stdout);
    let check = client.remote(&["check", "--link", "there"]);
    assert_eq!(check.code, Some(0), "{}", check.log);

    fs::remove_file(client.root().join(".cargo/config.toml")).unwrap();
    client.build(&["--link", "there"]);
    let zig = fs::read_to_string(client.dir.join("zig")).unwrap();
    let default = if arch == "aarch64" { "11.0" } else { "10.12" };
    let expected = format!("-target {arch}-macos.{default}-none ");
    assert!(zig.contains(&expected), "{expected} in {zig}");

    // Other builds do not ask for Zig.
    fs::remove_file(client.dir.join("commands")).unwrap();
    client.build(&[]);
    assert!(!client.commands().contains("--zig"));
    assert_eq!(output_of(&client.product("app")), "7 7\n");
}

#[cfg(target_os = "macos")]
#[test]
fn link_there_without_zig_is_reported() {
    let client = client_with_zig("zig-missing", ":");
    // As when Zig itself is missing.
    write_script(
        &client.server_home().join(".cargo/bin/cargo-zigbuild"),
        "exit 1\n",
    );
    let built = client.remote(&["build", "--link", "there"]);
    assert_eq!(built.code, Some(1), "{}", built.log);
    let install = install_line("cargo install --locked cargo-zigbuild");
    assert!(built.log.contains(&install), "{}", built.log);
    let download = "https://ziglang.org/download/";
    assert!(built.log.contains(download), "{}", built.log);
    assert!(!client.commands().contains("remote-build"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_missing_framework_is_explained() {
    let hint = "Without `--link there`";
    let fails_with = |name: &str, message: &str| {
        let link = format!("echo 'error: {message}' >&2; exit 1");
        let client = client_with_zig(name, &link);
        let built = client.remote(&["build", "--link", "there"]);
        assert_eq!(built.code, Some(101), "{}", built.log);
        assert!(built.log.contains(message), "{}", built.log);
        built.log
    };
    for (name, message) in [
        (
            "zig-framework",
            "unable to find system framework \"CoreFoundation\". searched paths: none",
        ),
        (
            "zig-library",
            "unable to find dynamic system library \"objc\" using strategy paths_first. \
             searched paths:",
        ),
    ] {
        let log = fails_with(name, message);
        assert!(log.contains("Apple's SDK"), "{log}");
        assert!(log.contains(hint), "{log}");
    }
    let log = fails_with("zig-other-error", "undefined symbol: _name");
    assert!(!log.contains(hint), "{log}");
}
