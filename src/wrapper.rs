//! Runs as Cargo's `RUSTC_WORKSPACE_WRAPPER`.
//!
//! Cargo recompiles every crate above an edited one. For library crates this
//! wrapper avoids that in two steps:
//!
//! 1. If an edit cannot be seen from other crates (see `interface`), the crate
//!    is compiled, but keeps the metadata it had before.
//! 2. If neither a crate's own inputs nor the metadata of its dependencies
//!    changed, it is not compiled at all.
//!
//! Binaries, tests and proc macros contain code from their dependencies, so
//! those always run rustc. Anything unexpected also just runs rustc.

use crate::{interface, rlib};
use anyhow::{Context, Result, bail};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Set by `cargo speedup build`; names the file for reporting what happened.
pub const LOG: &str = "CARGO_SPEEDUP_LOG";

pub fn main(args: Vec<OsString>) -> ! {
    let code = run(&args).unwrap_or_else(|e| {
        eprintln!("error: cargo-speedup: {e:#}");
        1
    });
    std::process::exit(code)
}

fn log(line: &str) {
    if let Some(path) = std::env::var_os(LOG)
        && let Ok(mut f) = fs::OpenOptions::new().append(true).create(true).open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

fn run(args: &[OsString]) -> Result<i32> {
    let unit = args
        .iter()
        .map(|a| a.to_str())
        .collect::<Option<Vec<_>>>()
        .and_then(|a| Unit::parse(&a));
    let Some(unit) = unit else {
        return plain(args);
    };
    if !unit.is_lib {
        return link(args, &unit);
    }
    // An error here comes before anything was compiled, so rustc can take over.
    let Ok(now) = Inputs::read(&unit) else {
        return plain(args);
    };
    if let Some(old) = State::load(&unit) {
        if old.common == now.common && old.same_files() && unit.outputs_intact(&old.outputs) {
            return reuse(&unit, &old);
        }
        if unit.can_freeze
            && old.common == now.common
            && unit.outputs_intact(&old.outputs)
            && let Some(files) = old.same_interface()
            && let Some(rlib) = unit.read_kept_rlib()
        {
            return freeze(args, &unit, &old, files, &rlib);
        }
    }
    compile(args, &unit, &now)
}

fn plain(args: &[OsString]) -> Result<i32> {
    let status = Command::new(&args[0]).args(&args[1..]).status()?;
    Ok(status.code().unwrap_or(1))
}

struct Unit {
    args: Vec<String>,
    name: String,
    /// Compiled to an rlib or metadata only: no code from dependencies inside.
    is_lib: bool,
    can_freeze: bool,
    links: bool,
    /// Built as a shared library.
    shared: bool,
    out_dir: PathBuf,
    /// `<out_dir>/lib<name><hash>`, without an extension.
    stem: String,
    externs: Vec<PathBuf>,
    state_file: PathBuf,
}

/// Unstable flags (`-Z name` or `-Zname`) that let other crates see bodies of
/// ordinary functions even without optimization.
const SHARES_BODIES: &[&str] = &[
    "always-encode-mir",
    "cross-crate-inline-threshold",
    "hint-mostly-unused",
    "inline-mir",
    "mir-opt-level",
];

impl Unit {
    fn parse(args: &[&str]) -> Option<Self> {
        let (mut name, mut out_dir, mut extra) = (None, None, "");
        let (mut types, mut emit, mut externs) = (vec![], vec![], vec![]);
        let mut can_freeze = true;
        let mut test = false;
        let mut it = args.iter().skip(1).copied();
        while let Some(arg) = it.next() {
            let (flag, mut value) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v)),
                _ if arg.starts_with("-C") && arg.len() > 2 => ("-C", Some(&arg[2..])),
                _ => (arg, None),
            };
            let mut value = || value.take().or_else(|| it.next());
            match flag {
                "--crate-name" => name = value(),
                "--crate-type" => types.extend(value()?.split(',')),
                "--emit" => emit.extend(value()?.split(',')),
                "--out-dir" => out_dir = value(),
                "--test" => test = true,
                "--extern" => {
                    if let Some((_, path)) = value()?.split_once('=') {
                        externs.push(PathBuf::from(path));
                    }
                }
                "-C" | "--codegen" => match value()?.split_once('=') {
                    Some(("extra-filename", v)) => extra = v,
                    // Optimized crates share the bodies of small functions.
                    Some(("opt-level", v)) => can_freeze &= v == "0",
                    Some(("lto" | "linker-plugin-lto", _)) => can_freeze = false,
                    // On Linux, objects would point at debuginfo in a temporary
                    // place. Elsewhere it stays inside the .rlib.
                    Some(("split-debuginfo", v)) => {
                        can_freeze &= v == "off" || !cfg!(target_os = "linux");
                    }
                    _ => {}
                },
                "-O" => can_freeze = false,
                _ if SHARES_BODIES.iter().any(|f| arg.contains(f)) => can_freeze = false,
                _ if flag.starts_with('@') || flag == "--print" || flag == "-" => return None,
                _ => {}
            }
        }
        let name = name?;
        let out_dir = std::path::absolute(out_dir?).ok()?;
        if !emit.contains(&"metadata") && !emit.contains(&"link") {
            return None;
        }
        let is_lib = !test
            && emit.contains(&"metadata")
            && !types.is_empty()
            && types.iter().all(|t| *t == "lib" || *t == "rlib");
        // Cargo marks the root of a target directory with this file.
        let target = out_dir
            .ancestors()
            .find(|d| d.join("CACHEDIR.TAG").is_file())?;
        let id = blake3::hash(format!("{}{name}{extra}", out_dir.display()).as_bytes());
        Some(Self {
            args: args.iter().map(|a| a.to_string()).collect(),
            is_lib,
            can_freeze,
            links: emit.contains(&"link"),
            shared: !test
                && types
                    .iter()
                    .any(|t| matches!(*t, "proc-macro" | "dylib" | "cdylib")),
            stem: format!("lib{name}{extra}"),
            state_file: target
                .join("cargo-speedup-state")
                .join(format!("{name}-{}.json", &id.to_hex()[..16])),
            name: name.to_string(),
            out_dir,
            externs,
        })
    }

    fn output(&self, ext: &str) -> PathBuf {
        self.out_dir.join(format!("{}.{ext}", self.stem))
    }

    fn dep_info(&self) -> PathBuf {
        self.out_dir
            .join(format!("{}.d", &self.stem["lib".len()..]))
    }

    /// Second link to the .rlib: Cargo deletes the original before it calls us.
    fn kept_rlib(&self) -> PathBuf {
        self.state_file.with_extension("rlib")
    }

    fn keep_rlib(&self) -> Result<()> {
        link_file(&self.output("rlib"), &self.kept_rlib())
    }

    /// Empty if the unit makes no .rlib. `None` if we could not write it back.
    fn read_kept_rlib(&self) -> Option<Vec<u8>> {
        if !self.links {
            return Some(vec![]);
        }
        fs::read(self.kept_rlib())
            .ok()
            .filter(|r| rlib::supported(r))
    }

    fn output_files(&self) -> Vec<PathBuf> {
        let mut files = vec![self.output("rmeta"), self.dep_info()];
        if self.links {
            files.push(self.kept_rlib());
        }
        files
    }

    /// Whether the outputs are still those of the recorded compilation.
    fn outputs_intact(&self, recorded: &[String]) -> bool {
        self.output_marks().is_ok_and(|m| m == recorded)
    }

    fn output_marks(&self) -> Result<Vec<String>> {
        // The metadata is what matters and is small. A failed rustc can leave
        // a new one behind. Nothing else writes to the other two.
        let mut marks = vec![hash_file(&self.output("rmeta"))?];
        for f in &self.output_files()[1..] {
            let meta = fs::metadata(f).with_context(|| f.display().to_string())?;
            marks.push(meta.len().to_string());
        }
        Ok(marks)
    }
}

/// Links are instant and take no space; not every file system has them.
fn link_file(from: &Path, to: &Path) -> Result<()> {
    let _ = fs::remove_file(to);
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::hard_link(from, to).is_err() {
        fs::copy(from, to)?;
    }
    Ok(())
}

fn hash_file(p: &Path) -> Result<String> {
    let bytes = fs::read(p).with_context(|| p.display().to_string())?;
    Ok(blake3::hash(&bytes).to_string())
}

/// Everything but the crate's own source files.
struct Inputs {
    common: String,
}

impl Inputs {
    fn read(unit: &Unit) -> Result<Self> {
        let mut h = blake3::Hasher::new();
        let mut add = |s: &str| {
            h.update(&(s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        };
        let rustc = Path::new(&unit.args[0]);
        if let Ok(time) = fs::metadata(rustc).and_then(|m| m.modified()) {
            add(&time.duration_since(UNIX_EPOCH)?.as_nanos().to_string());
        }
        add(&std::env::current_dir()?.display().to_string());
        // The width of the terminal changes nothing but how messages look.
        for a in unit
            .args
            .iter()
            .filter(|a| !a.starts_with("--diagnostic-width"))
        {
            add(a);
        }
        let env: BTreeMap<_, _> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v)))
            .filter(|(k, _)| k == "OUT_DIR" || k.starts_with("CARGO_"))
            .filter(|(k, _)| {
                !["CARGO_MAKEFLAGS", LOG].contains(&k.as_str()) && !k.starts_with("CARGO_TERM_")
            })
            .collect();
        for (k, v) in env {
            add(&k);
            add(&v.to_string_lossy());
        }
        for path in &unit.externs {
            // A library's metadata is all that its users see while compiling.
            let meta = path.with_extension("rmeta");
            let seen = if path.extension().is_some_and(|e| e == "rlib") && meta.exists() {
                &meta
            } else {
                path
            };
            add(&hash_file(seen)?);
        }
        Ok(Self {
            common: h.finalize().to_string(),
        })
    }
}

/// The crate's own files, by path.
type Files = BTreeMap<String, Vec<u8>>;

fn read_files<'a>(paths: impl IntoIterator<Item = &'a String>) -> Result<Files> {
    paths
        .into_iter()
        .map(|p| Ok((p.clone(), fs::read(p).with_context(|| p.clone())?)))
        .collect()
}

/// Content hashes of the crate's own files, by path.
type Sources = BTreeMap<String, String>;

fn hash_files(files: &Files) -> Sources {
    files
        .iter()
        .map(|(p, b)| (p.clone(), blake3::hash(b).to_string()))
        .collect()
}

/// What the last successful compilation of a unit saw and said.
struct State {
    common: String,
    sources: Sources,
    /// Equal hashes mean that no other crate can see a difference.
    interface: String,
    /// Variables read with `env!`.
    env: BTreeMap<String, Option<String>>,
    outputs: Vec<String>,
    /// rustc's messages, to repeat warnings when it is not run.
    messages: Vec<String>,
    frozen: bool,
}

impl State {
    fn load(unit: &Unit) -> Option<Self> {
        let v: Json = serde_json::from_slice(&fs::read(&unit.state_file).ok()?).ok()?;
        let text = |v: &Json| v.as_str().map(str::to_string);
        let state = Self {
            common: text(&v["common"])?,
            sources: v["sources"]
                .as_object()?
                .iter()
                .map(|(k, s)| Some((k.clone(), text(s)?)))
                .collect::<Option<_>>()?,
            interface: text(&v["interface"])?,
            env: v["env"]
                .as_object()?
                .iter()
                .map(|(k, v)| (k.clone(), text(v)))
                .collect(),
            outputs: v["outputs"]
                .as_array()?
                .iter()
                .map(text)
                .collect::<Option<_>>()?,
            messages: v["messages"]
                .as_array()?
                .iter()
                .map(text)
                .collect::<Option<_>>()?,
            frozen: v["frozen"].as_bool()?,
        };
        let same_env = state.env.iter().all(|(k, v)| std::env::var(k).ok() == *v);
        same_env.then_some(state)
    }

    fn save(&self, unit: &Unit) -> Result<()> {
        let v = json!({
            "common": self.common, "sources": self.sources,
            "interface": self.interface, "env": self.env,
            "outputs": self.outputs, "messages": self.messages, "frozen": self.frozen,
            "rmeta": unit.output("rmeta"),
        });
        let dir = unit.state_file.parent().context("no state directory")?;
        fs::create_dir_all(dir)?;
        let tmp = unit
            .state_file
            .with_extension(format!("tmp{}", std::process::id()));
        fs::write(&tmp, v.to_string())?;
        fs::rename(tmp, &unit.state_file)?;
        Ok(())
    }

    fn same_files(&self) -> bool {
        read_files(self.sources.keys()).is_ok_and(|f| hash_files(&f) == self.sources)
    }

    /// The current files, if they only differ in ways no other crate can see.
    fn same_interface(&self) -> Option<Files> {
        let files = read_files(self.sources.keys()).ok()?;
        (interface::hash(&files) == self.interface).then_some(files)
    }
}

/// Source files and `env!` variables, from rustc's dep-info file.
fn parse_dep_info(text: &str) -> (Vec<String>, BTreeMap<String, Option<String>>) {
    let mut files = Vec::new();
    let mut env = BTreeMap::new();
    for line in text.lines() {
        if let Some(var) = line.strip_prefix("# env-dep:") {
            let name = var.split('=').next().unwrap_or(var).to_string();
            let value = std::env::var(&name).ok();
            env.insert(name, value);
        } else if let Some(file) = line.strip_suffix(':')
            && !line.starts_with('#')
        {
            // rustc lists every source as a target without prerequisites.
            files.push(file.replace("\\ ", " "));
        }
    }
    (files, env)
}

fn touch(path: &Path) -> Result<()> {
    let f = fs::OpenOptions::new().append(true).open(path)?;
    f.set_modified(SystemTime::now())?;
    Ok(())
}

fn announce(path: &Path, emit: &str) {
    let msg = json!({"$message_type": "artifact", "artifact": path, "emit": emit});
    eprintln!("{msg}");
}

fn is_artifact(line: &str) -> bool {
    line.starts_with('{') && line.contains(r#""$message_type":"artifact""#)
}

/// Neither this crate nor what it sees of its dependencies changed.
fn reuse(unit: &Unit, old: &State) -> Result<i32> {
    if unit.links {
        link_file(&unit.kept_rlib(), &unit.output("rlib"))?;
        touch(&unit.output("rlib"))?;
    }
    // Cargo compares the ages of outputs and inputs.
    for f in unit.output_files() {
        touch(&f)?;
    }
    for m in &old.messages {
        eprintln!("{m}");
    }
    announce(&unit.dep_info(), "dep-info");
    announce(&unit.output("rmeta"), "metadata");
    if unit.links {
        announce(&unit.output("rlib"), "link");
    }
    log(&format!("reused {}", unit.name));
    Ok(0)
}

/// Runs rustc, passing its messages on as they come. Returns them as well.
fn stream(
    program: &OsString,
    args: &[OsString],
    show: impl Fn(&str) -> bool,
) -> Result<(i32, Vec<String>)> {
    let mut child = Command::new(program)
        .args(args)
        .stderr(Stdio::piped())
        .spawn()?;
    let mut lines = Vec::new();
    let mut err = BufReader::new(child.stderr.take().context("no stderr")?);
    let mut buf = Vec::new();
    while err.read_until(b'\n', &mut buf)? > 0 {
        let line = String::from_utf8_lossy(&buf)
            .trim_end_matches(['\n', '\r'])
            .to_string();
        buf.clear();
        if show(&line) {
            eprintln!("{line}");
        }
        lines.push(line);
    }
    Ok((child.wait()?.code().unwrap_or(1), lines))
}

/// An ordinary compilation, remembered for next time.
fn compile(args: &[OsString], unit: &Unit, now: &Inputs) -> Result<i32> {
    let started = SystemTime::now();
    let (code, lines) = stream(&args[0], &args[1..], |_| true)?;
    if code == 0 {
        // Failing to remember only costs time later.
        let _ = fs::remove_file(&unit.state_file);
        let _ = remember(unit, now, lines, started);
    }
    log(&format!("compiled {}", unit.name));
    Ok(code)
}

fn remember(unit: &Unit, now: &Inputs, lines: Vec<String>, started: SystemTime) -> Result<()> {
    let (files, env) = parse_dep_info(&fs::read_to_string(unit.dep_info())?);
    for f in &files {
        if fs::metadata(f)?.modified()? >= started {
            return Ok(()); // edited meanwhile; unclear which version was compiled
        }
    }
    let files = read_files(&files)?;
    if unit.links {
        unit.keep_rlib()?;
    }
    State {
        common: now.common.clone(),
        sources: hash_files(&files),
        interface: interface::hash(&files),
        env,
        outputs: unit.output_marks()?,
        messages: lines.into_iter().filter(|l| !is_artifact(l)).collect(),
        frozen: false,
    }
    .save(unit)
}

/// Compile the crate, but let the others keep seeing its previous metadata.
fn freeze(
    args: &[OsString],
    unit: &Unit,
    old: &State,
    files: Files,
    old_rlib: &[u8],
) -> Result<i32> {
    let tmp = unit.out_dir.join(format!("{}.speedup", unit.stem));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    // The metadata is known already, so crates above can start right away.
    touch(&unit.output("rmeta"))?;
    announce(&unit.output("rmeta"), "metadata");

    let mut args = args.to_vec();
    let real = unit.out_dir.to_str().context("odd out-dir")?;
    let mut replaced = false;
    for i in 0..args.len() {
        if args[i] == "--out-dir" && i + 1 < args.len() {
            args[i + 1] = tmp.clone().into();
            replaced = true;
        } else if args[i]
            .to_str()
            .is_some_and(|a| a.starts_with("--out-dir="))
        {
            args[i] = format!("--out-dir={}", tmp.display()).into();
            replaced = true;
        }
    }
    let result = if replaced {
        frozen_compile(&args, unit, old, files, &tmp, real, old_rlib)
    } else {
        Err(anyhow::anyhow!("no --out-dir"))
    };
    let _ = fs::remove_dir_all(&tmp);
    log(&format!("body-only {}", unit.name));
    result
}

fn frozen_compile(
    args: &[OsString],
    unit: &Unit,
    old: &State,
    files: Files,
    tmp: &Path,
    real: &str,
    old_rlib: &[u8],
) -> Result<i32> {
    let (code, lines) = stream(&args[0], &args[1..], |l| !is_artifact(l))?;
    if code != 0 {
        return Ok(code);
    }
    let tmp_name = tmp.to_str().context("odd path")?;
    let dep_name = unit.dep_info();
    let dep_info = fs::read_to_string(tmp.join(dep_name.file_name().context("no name")?))?;
    let (listed, env) = parse_dep_info(&dep_info);
    let compiled = read_files(&listed)?;
    for (path, bytes) in &compiled {
        // The decision to keep the metadata was made on what we read before.
        if files.get(path).is_some_and(|f| f != bytes) {
            bail!("{path} changed during the build; build again");
        }
    }
    // A failure so far left the previous outputs and state as they were. One
    // from here on leaves no state, and thus a full compilation next time.
    fs::remove_file(&unit.state_file)?;
    if unit.links {
        let rlib = unit.output("rlib");
        let new = fs::read(tmp.join(rlib.file_name().context("no name")?))?;
        let merged = rlib::with_metadata_of(&new, old_rlib)?;
        let part = tmp.join("merged");
        fs::write(&part, merged)?;
        fs::rename(part, &rlib)?;
        unit.keep_rlib()?;
        announce(&rlib, "link");
    }
    fs::write(&dep_name, dep_info.replace(tmp_name, real))?;
    announce(&dep_name, "dep-info");
    State {
        common: old.common.clone(),
        sources: hash_files(&compiled),
        interface: interface::hash(&compiled),
        env,
        outputs: unit.output_marks()?,
        messages: lines.into_iter().filter(|l| !is_artifact(l)).collect(),
        frozen: true,
    }
    .save(unit)?;
    Ok(0)
}

/// How linkers complain about a missing symbol. Microsoft's messages are
/// translated, their numbers are not.
const UNDEFINED: &[&str] = &[
    "undefined symbol",
    "undefined reference",
    "Undefined symbols",
    "LNK2001",
    "LNK2019",
];

/// Binaries, tests, proc macros: always compiled and linked for real.
fn link(args: &[OsString], unit: &Unit) -> Result<i32> {
    let mut args = args.to_vec();
    if cfg!(target_os = "linux") && unit.shared && !frozen_states(unit).is_empty() {
        // On Linux, shared libraries may have undefined symbols unless told
        // otherwise, and would then fail only when loaded.
        args.push("-Clink-arg=-Wl,-z,defs".into());
    }
    let (code, lines) = stream(&args[0], &args[1..], |_| true)?;
    // Old metadata may promise an instance of a generic function that the new
    // code no longer contains. Rare, and the linker notices.
    let missing = |l: &String| UNDEFINED.iter().any(|u| l.contains(u));
    if code != 0 && lines.iter().any(missing) && thaw(unit) {
        log("retry");
    }
    Ok(code)
}

/// State files and metadata of crates that kept their old metadata.
fn frozen_states(unit: &Unit) -> Vec<(PathBuf, PathBuf)> {
    let entries = unit.state_file.parent().and_then(|d| fs::read_dir(d).ok());
    entries
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|p| {
            let v: Json = serde_json::from_slice(&fs::read(&p).ok()?).ok()?;
            let rmeta = v["rmeta"].as_str()?.into();
            (v["frozen"] == true).then_some((p, rmeta))
        })
        .collect()
}

/// Forget kept metadata, so that Cargo rebuilds those crates in full.
fn thaw(unit: &Unit) -> bool {
    let frozen = frozen_states(unit);
    for (state, rmeta) in &frozen {
        let _ = fs::remove_file(rmeta);
        let _ = fs::remove_file(state);
    }
    !frozen.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_is_only_kept_for_unoptimized_crates() {
        let dir = std::env::temp_dir().join(format!("speedup-unit-{}", std::process::id()));
        fs::create_dir_all(dir.join("deps")).unwrap();
        fs::write(dir.join("CACHEDIR.TAG"), "").unwrap();
        let out = dir.join("deps").display().to_string();
        let can_freeze = |more: &str| {
            let base = format!("rustc --crate-name a --crate-type lib --emit=metadata,link {more}");
            let mut args: Vec<&str> = base.split_whitespace().collect();
            args.extend(["--out-dir", &out]);
            Unit::parse(&args).unwrap().can_freeze
        };
        assert!(can_freeze("-C opt-level=0 -C debuginfo=2"));
        let unpacked = can_freeze("-C split-debuginfo=unpacked");
        assert_eq!(unpacked, !cfg!(target_os = "linux"));
        for flags in [
            "-C opt-level=1",
            "-Copt-level=s",
            "-O",
            "-Zinline-mir",
            "-Z inline-mir=yes",
            "-Zmir-opt-level=2",
            "-C lto=thin",
        ] {
            assert!(!can_freeze(flags), "{flags}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
