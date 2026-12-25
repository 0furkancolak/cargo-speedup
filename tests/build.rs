//! `cargo speedup build` must behave exactly like `cargo build`, only faster.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Ws {
    root: PathBuf,
    /// Cargo turns this off by itself when it runs in CI.
    incremental: bool,
}

struct Built {
    ok: bool,
    log: String,
}

impl Built {
    fn skipped(&self) -> bool {
        self.log.contains("cargo-speedup: skipped")
    }
}

const CORE: &str = "\
pub mod part;
pub struct P(pub u32);
pub fn plain(x: u32) -> u32 { x + 1 }
pub fn generic<T: Into<u32>>(x: T) -> u32 { x.into() + 10 }
#[inline]
pub fn inlined() -> u32 { 100 }
pub const fn konst() -> usize { 3 }
impl Drop for P { fn drop(&mut self) { println!(\"drop {}\", self.0); } }
pub fn text() -> &'static str { include_str!(\"text.txt\") }
";

impl Ws {
    /// app -> mid -> core, mid -> mac (proc macro) -> core, app -> side -> core
    ///
    /// A proc macro contains the code of `core`, and some linkers write a new id
    /// into every file. `mid` may thus be compiled again; `side` never needs it.
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("build")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        let ws = Self {
            root,
            incremental: true,
        };
        let package = |name: &str, more: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}")
        };
        ws.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mid\", \"side\", \"core\", \"mac\"]\nresolver = \"2\"\n",
        );
        ws.write("core/Cargo.toml", &package("corelib", ""));
        ws.write("core/src/lib.rs", CORE);
        ws.write("core/src/text.txt", "one");
        ws.write("core/src/part.rs", "pub fn part() -> u32 { 7 }\n");
        ws.write(
            "mac/Cargo.toml",
            &package(
                "mac",
                "[lib]\nproc-macro = true\n[dependencies]\ncorelib = { path = \"../core\" }\n",
            ),
        );
        ws.write(
            "mac/src/lib.rs",
            "#[proc_macro] pub fn at_build(_: proc_macro::TokenStream) -> proc_macro::TokenStream \
             { corelib::plain(0).to_string().parse().unwrap() }\n",
        );
        ws.write(
            "mid/Cargo.toml",
            &package(
                "mid",
                "[dependencies]\ncorelib = { path = \"../core\" }\nmac = { path = \"../mac\" }\n",
            ),
        );
        ws.write(
            "mid/src/lib.rs",
            "pub fn all() -> String {\n let _p = corelib::P(5);\n let unused = 1;\n \
             let a = [0u8; corelib::konst()];\n \
             format!(\"{} {} {} {} {} {} {}\", corelib::plain(1), corelib::generic(2u8), \
             corelib::inlined(), a.len(), corelib::part::part(), corelib::text(), \
             mac::at_build!())\n}\n",
        );
        ws.write(
            "side/Cargo.toml",
            &package("side", "[dependencies]\ncorelib = { path = \"../core\" }\n"),
        );
        ws.write(
            "side/src/lib.rs",
            "pub fn side() -> u32 { let forgotten = 1; corelib::plain(2) + corelib::generic(3u8) }\n",
        );
        ws.write(
            "app/Cargo.toml",
            &package(
                "app",
                "[dependencies]\ncorelib = { path = \"../core\" }\nmid = { path = \"../mid\" }\n\
                 side = { path = \"../side\" }\n",
            ),
        );
        ws.write(
            "app/src/main.rs",
            "fn main() { println!(\"{} {} {}\", mid::all(), side::side(), corelib::plain(1)); }\n\
             #[test] fn t() { assert_eq!(corelib::plain(1), 2); }\n",
        );
        ws
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn edit(&self, file: &str, from: &str, to: &str) {
        let text = fs::read_to_string(self.root.join(file)).unwrap();
        assert!(text.contains(from), "{from} not in {file}");
        self.write(file, &text.replace(from, to));
    }

    fn cargo(&self, fast: bool, args: &[&str]) -> Built {
        let mut cmd = if fast {
            let mut c = Command::new(env!("CARGO_BIN_EXE_cargo-speedup"));
            c.arg("speedup");
            c
        } else {
            Command::new(env!("CARGO"))
        };
        let dir = if fast { "target/fast" } else { "target/plain" };
        let out = cmd
            .current_dir(&self.root)
            .args(args)
            .args(["--target-dir", dir])
            .env(
                "CARGO_INCREMENTAL",
                if self.incremental { "1" } else { "0" },
            )
            .output()
            .unwrap();
        Built {
            ok: out.status.success(),
            log: String::from_utf8_lossy(&out.stderr).into(),
        }
    }

    fn output(&self, dir: &str) -> String {
        let out = Command::new(
            self.root
                .join(dir)
                .join("debug")
                .join(format!("app{}", std::env::consts::EXE_SUFFIX)),
        )
        .output()
        .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    }

    /// Build both ways and compare what the programs print.
    fn same(&self, what: &str) -> Built {
        let plain = self.cargo(false, &["build"]);
        let fast = self.cargo(true, &["build"]);
        assert!(plain.ok, "{what}: {}", plain.log);
        assert!(fast.ok, "{what}: {}", fast.log);
        assert_eq!(
            self.output("target/fast"),
            self.output("target/plain"),
            "{what}"
        );
        fast
    }
}

#[test]
fn programs_match_after_every_kind_of_edit() {
    every_kind_of_edit(Ws::new("edits"));
}

#[test]
fn programs_match_without_incremental_compilation() {
    let mut ws = Ws::new("edits-not-incremental");
    ws.incremental = false;
    every_kind_of_edit(ws);
}

fn every_kind_of_edit(ws: Ws) {
    ws.same("first build");
    // The macro runs `plain` at build time, so this must reach `mid` too.
    ws.same("nothing");
    ws.edit("core/src/lib.rs", "x + 1 }", "x + 2 }");
    ws.same("body that a proc macro executes");
    assert!(ws.output("target/fast").contains("one 2"));

    ws.edit(
        "core/src/part.rs",
        "{ 7 }",
        "{ let mut v = vec![1u64];\n v.push(2);\n v.len() as u32 }",
    );
    assert!(ws.same("plain body, other file, more lines").skipped());
    ws.edit("core/src/lib.rs", "drop {}", "dropped {}");
    assert!(ws.same("Drop body").skipped());

    ws.edit(
        "core/src/lib.rs",
        "pub fn plain(x: u32) -> u32 { x + 2 }",
        "fn helper(x: u32) -> u64 { x as u64 + 3 }\n\
         pub fn plain(x: u32) -> u32 { helper(x) as u32 }\n\
         #[cfg(test)] mod tests { #[test] fn t() {} }",
    );
    assert!(ws.same("new private helper and test").ok);
    ws.edit(
        "core/src/part.rs",
        "pub fn",
        "fn extra() -> u8 { 1 }\npub fn",
    );
    ws.edit("core/src/part.rs", "v.len()", "extra(); v.len()");
    assert!(ws.same("another private helper").skipped());

    // Appended, so that the numbers rustc gives to other impls stay the same.
    let private = "use std::collections::BTreeMap;\nconst START: u32 = 40;\n\
                   #[derive(Clone, Debug)] struct Count(BTreeMap<u32, u32>);\n\
                   impl Count { pub fn sum(&self) -> u32 { self.0.values().sum() } }\n\
                   impl Drop for Count { fn drop(&mut self) { println!(\"count\"); } }\n";
    let part = fs::read_to_string(ws.root.join("core/src/part.rs")).unwrap();
    ws.write("core/src/part.rs", &format!("{part}{private}"));
    ws.edit(
        "core/src/part.rs",
        "extra();",
        "println!(\"{}\", Count(BTreeMap::from([(1, START)])).clone().sum());",
    );
    assert!(ws.same("private types and values").skipped());
    assert!(ws.output("target/fast").contains("count"));
    ws.edit("core/src/part.rs", "u32 = 40", "u32 = 41");
    assert!(ws.same("private constant").skipped());
    assert!(ws.output("target/fast").contains("41"));
    // Before the impls of `P`, whose functions get new names from this.
    ws.edit(
        "core/src/lib.rs",
        "pub struct P(",
        "struct Z; impl Z { fn z(&self) {} }\npub struct P(",
    );
    let shifted = ws.same("private impl before a public one");
    assert!(!shifted.log.contains("retrying"), "{}", shifted.log);

    for (from, to) in [
        ("+ 10", "+ 20"),
        ("{ 100 }", "{ 200 }"),
        ("{ 3 }", "{ 4 }"),
        ("-> u32 { x.into()", "-> u32 { 1 + x.into()"),
        (
            "pub struct P(pub u32);",
            "#[repr(align(64))] pub struct P(pub u32);",
        ),
    ] {
        ws.edit("core/src/lib.rs", from, to);
        ws.same(to);
    }
    ws.write("core/src/text.txt", "two");
    ws.same("included file");
    ws.write("core/src/lib.rs", CORE);
    ws.same("everything back");
    ws.edit("mid/src/lib.rs", "let unused = 1;", "let unused = 2;");
    ws.same("crate in the middle");
}

#[test]
fn warnings_are_repeated_like_cargo_does() {
    let ws = Ws::new("warnings");
    assert!(
        ws.same("first")
            .log
            .contains("unused variable: `forgotten`")
    );
    ws.edit("core/src/part.rs", "{ 7 }", "{ 8 }");
    let fast = ws.same("edit below the warning");
    assert!(
        fast.skipped() && fast.log.contains("unused variable: `forgotten`"),
        "{}",
        fast.log
    );
}

#[test]
fn errors_are_reported_and_do_not_lose_the_gain() {
    let ws = Ws::new("errors");
    ws.same("first");
    ws.edit("core/src/part.rs", "{ 7 }", "{ \"x\" }");
    for _ in 0..2 {
        let fast = ws.cargo(true, &["build"]);
        assert!(
            !fast.ok && fast.log.contains("mismatched types"),
            "{}",
            fast.log
        );
    }
    ws.edit("core/src/part.rs", "{ \"x\" }", "{ 9 }");
    assert!(ws.same("fixed").skipped());

    ws.edit("core/src/part.rs", "{ 9 }", "{ 10 }");
    let log = ws.cargo(true, &["build", "--explain"]).log;
    for line in [
        "corelib",
        "no other crate can see the change",
        "skipped  side",
        "built    app",
    ] {
        assert!(log.contains(line), "{line} not in: {log}");
    }
    ws.edit("core/src/part.rs", "-> u32", "-> u64");
    let log = ws.cargo(true, &["build", "--explain"]).log;
    assert!(
        log.contains("other crates can see a change: fn part in part.rs"),
        "{log}"
    );
    assert!(log.contains("uses corelib, which changed"), "{log}");
    ws.edit("core/src/part.rs", "-> u64", "-> u32");

    ws.edit("core/src/part.rs", "part()", "renamed()");
    let fast = ws.cargo(true, &["build"]);
    assert!(
        !fast.ok && fast.log.contains("cannot find function"),
        "{}",
        fast.log
    );
    ws.edit("core/src/part.rs", "renamed()", "part()");
    ws.same("renamed back");
}

#[test]
fn a_generic_instance_that_disappears_is_recovered() {
    let ws = Ws::new("instance");
    let generic = "pub struct G<T>(pub T);\nimpl<T: std::fmt::Debug> G<T> { pub fn show(&self) \
                   -> String { format!(\"<{:?}>\", self.0) } }\n";
    ws.write(
        "core/src/part.rs",
        &format!("{generic}pub fn part() -> String {{ G(1u16).show() }}\n"),
    );
    ws.edit(
        "mid/src/lib.rs",
        "let unused = 1;",
        "println!(\"{}\", corelib::part::G(3u16).show());",
    );
    ws.same("mid uses the instance that core made");
    ws.edit(
        "core/src/part.rs",
        "{ G(1u16).show() }",
        "{ String::new() }",
    );
    ws.same("core no longer makes it");
    ws.same("and again");
}

#[test]
fn check_and_test_work_too() {
    let ws = Ws::new("modes");
    for args in [&["check"][..], &["test", "--workspace"]] {
        let first = ws.cargo(true, args);
        assert!(first.ok, "{}", first.log);
        ws.edit("core/src/part.rs", "u32 {", "u32 { let _ = 1;");
        let second = ws.cargo(true, args);
        assert!(second.ok && second.skipped(), "{args:?}: {}", second.log);
    }
    // A body that breaks a test in another crate must break it here as well.
    ws.edit("core/src/lib.rs", "x + 1 }", "x + 5 }");
    assert!(!ws.cargo(true, &["test", "--workspace"]).ok);
}
