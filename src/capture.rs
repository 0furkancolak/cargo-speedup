//! Records a link step on one machine and repeats it on another.

use crate::project::stdout;
use crate::wrapper::{UNDEFINED, hash_file};
use anyhow::{Context, Result};
use serde_json::{Value as Json, json};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Set on the server; names the folder that links are recorded in.
pub const DIR: &str = "CARGO_SPEEDUP_CAPTURE";
/// If set, only links with their output below this folder are recorded.
pub const ONLY: &str = "CARGO_SPEEDUP_CAPTURE_ONLY";
/// A recorded link leaves this and its id in place of the output file.
pub const MARKER: &str = "cargo-speedup-capture:";
/// How much of a hash goes into a file name: enough to tell files apart.
const HASH_DIGITS: usize = 16;

pub enum Linked {
    Done,
    UndefinedSymbols(String),
    Failed { code: i32, output: String },
}

/// Runs in place of the linker.
pub fn main(args: Vec<OsString>) -> ! {
    let code = run(&args).unwrap_or_else(|e| {
        eprintln!("error: cargo-speedup: {e:#}");
        1
    });
    std::process::exit(code)
}

fn run(args: &[OsString]) -> Result<i32> {
    let dir = std::env::var_os(DIR).context("no capture folder")?;
    let text: Vec<String> = args
        .iter()
        .map(|a| a.to_str().map(str::to_string))
        .collect::<Option<_>>()
        .context("a linker argument is not UTF-8")?;
    let only = std::env::var_os(ONLY);
    let wanted = output_of(&expand(&text)?).is_some_and(|out| {
        only.as_ref()
            .is_none_or(|folder| Path::new(out).starts_with(folder))
    });
    if wanted {
        record(&text, Path::new(&dir))?;
        return Ok(0);
    }
    // Build scripts and proc macros run on this machine, so link them for real.
    let status = Command::new("cc").args(args).status().context("cc")?;
    Ok(status.code().unwrap_or(1))
}

/// Replaces each `@file` argument with the arguments listed in the file.
fn expand(args: &[String]) -> Result<Vec<String>> {
    let mut all = Vec::new();
    for arg in args {
        // Like `cc`: without such a file, the argument means itself.
        match arg.strip_prefix('@').filter(|f| Path::new(f).is_file()) {
            Some(file) => {
                let listed = fs::read_to_string(file).with_context(|| file.to_string())?;
                all.extend(listed.lines().map(unescape));
            }
            None => all.push(arg.clone()),
        }
    }
    Ok(all)
}

/// A backslash in a response file stands for the character after it.
fn unescape(line: &str) -> String {
    let mut chars = line.chars();
    let mut plain = String::new();
    while let Some(c) = chars.next() {
        plain.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    plain
}

fn output_of(args: &[String]) -> Option<&str> {
    let flag = args.iter().position(|a| a == "-o")?;
    args.get(flag + 1).map(String::as_str)
}

/// Splits off what stands before a path in `-Wl,/path` and `-Wl,--flag=/path`.
fn split_prefix(arg: &str) -> (&str, &str) {
    let Some(rest) = arg.strip_prefix("-Wl,") else {
        return ("", arg);
    };
    let flag = match rest.split_once('=') {
        Some((flag, _)) if rest.starts_with('-') => flag.len() + "=".len(),
        _ => 0,
    };
    arg.split_at("-Wl,".len() + flag)
}

pub fn record(args: &[String], dir: &Path) -> Result<()> {
    let args = expand(args)?;
    let out = Path::new(output_of(&args).context("the linker got no -o")?);
    let id = link_id(out)?;
    let folders = search_folders(&args);
    let uses_linker_of_rust = args.iter().any(|a| is_linker_of_rust(a));
    let mut entries = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if uses_linker_of_rust && (is_linker_of_rust(arg) || arg == "-fuse-ld=lld") {
            // It is in another folder on the other machine, which has its own linker.
        } else if arg == "-o" {
            rest.next();
            entries.extend([json!({"arg": arg}), json!({"output": true})]);
        } else if arg == "-L" {
            // Search folders of this machine mean nothing on the other one.
            rest.next();
        } else if let Some(archive) = static_library(arg, &folders) {
            entries.push(json!({"input": store(&archive, &dir.join("in"))?, "prefix": ""}));
        } else if !arg.starts_with("-L") {
            let (prefix, path) = split_prefix(arg);
            let path = Path::new(path);
            entries.push(if path.is_absolute() && path.is_file() {
                json!({"input": store(path, &dir.join("in"))?, "prefix": prefix})
            } else {
                json!({"arg": arg})
            });
        }
    }
    let links = dir.join("links");
    fs::create_dir_all(&links)?;
    let part = links.join(format!("{id}.part"));
    fs::write(&part, Json::from(entries).to_string())?;
    fs::rename(part, links.join(format!("{id}.json")))?;
    fs::write(out, format!("{MARKER}{id}")).with_context(|| out.display().to_string())
}

/// If the option names the folder with the linker that comes with Rust, which
/// rustc chooses by itself on x86-64 Linux.
fn is_linker_of_rust(arg: &str) -> bool {
    let folder = arg.strip_prefix("-B").map(Path::new);
    folder.is_some_and(|folder| folder.ends_with("gcc-ld"))
}

/// Names a link after its output. Cargo may give variants of a program the same
/// file name in different folders, so the path is part of the id.
fn link_id(out: &Path) -> Result<String> {
    let name = out
        .file_name()
        .and_then(|n| n.to_str())
        .context("odd output name")?;
    let path = std::path::absolute(out)?;
    let hash = blake3::hash(path.as_os_str().as_encoded_bytes()).to_string();
    Ok(format!("{name}-{}", &hash[..HASH_DIGITS]))
}

/// The folders that `-L <path>` and `-L<path>` name.
fn search_folders(args: &[String]) -> Vec<&Path> {
    let mut folders = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let folder = match arg.strip_prefix("-L") {
            Some("") => rest.next().map(String::as_str),
            joined => joined,
        };
        folders.extend(folder.map(Path::new));
    }
    folders
}

/// The archive that `-l<name>` means, if one of the folders has it.
fn static_library(arg: &str, folders: &[&Path]) -> Option<PathBuf> {
    let name = arg.strip_prefix("-l")?;
    let file = format!("lib{name}.a");
    folders.iter().map(|f| f.join(&file)).find(|a| a.is_file())
}

/// Copies an input under a name that changes with its content.
fn store(file: &Path, inputs: &Path) -> Result<String> {
    let hash = hash_file(file)?;
    let name = file.file_name().context("an input without a name")?;
    let name = format!(
        "{}-{}",
        &hash[..HASH_DIGITS],
        name.to_str().context("odd input name")?
    );
    let stored = inputs.join(&name);
    if !stored.is_file() {
        fs::create_dir_all(inputs)?;
        // Links run in parallel: nobody may see a half-written input.
        let part = inputs.join(format!("{name}.{}", std::process::id()));
        fs::copy(file, &part).with_context(|| file.display().to_string())?;
        fs::rename(part, stored)?;
    }
    Ok(name)
}

/// The id of the recorded link that `file` stands for, if it is one.
pub fn captured_id(file: &Path) -> Result<Option<String>> {
    // The file may be a large binary; a marker is shorter than this.
    let mut start = Vec::new();
    fs::File::open(file)
        .and_then(|f| f.take(1024).read_to_end(&mut start))
        .with_context(|| file.display().to_string())?;
    let id = start.strip_prefix(MARKER.as_bytes());
    Ok(id.map(|id| String::from_utf8_lossy(id).into_owned()))
}

/// Links what was recorded in `dir` under `id`, with this machine's `cc`.
pub fn replay(dir: &Path, id: &str, out: &Path) -> Result<Linked> {
    let mut part = out.as_os_str().to_owned();
    part.push(".linking");
    // shortcut: the arguments go on the command line; use a response file if
    // a link ever outgrows the system's limit.
    let mut cc = Command::new("cc");
    // As rustc does: we look for English messages in the output.
    cc.env("LC_ALL", "C");
    let entries = read_record(&dir.join("links").join(format!("{id}.json")))?;
    let has_arg = |wanted: fn(&str) -> bool| {
        let mut args = entries.iter().filter_map(|entry| entry["arg"].as_str());
        args.any(wanted)
    };
    if has_arg(|a| a == "-dynamiclib") && !has_arg(|a| a.contains("install_name")) {
        // Otherwise the library would name `part` as the place to find it.
        cc.args(["-Xlinker", "-install_name", "-Xlinker"]).arg(out);
    }
    for entry in &entries {
        if let Some(arg) = entry["arg"].as_str() {
            cc.arg(arg);
        } else if let Some(input) = entry["input"].as_str() {
            let mut arg = OsString::from(entry["prefix"].as_str().unwrap_or(""));
            arg.push(dir.join("in").join(input));
            cc.arg(arg);
        } else {
            cc.arg(&part);
        }
    }
    if cfg!(target_os = "macos") && std::env::var_os("SDKROOT").is_none() {
        // As rustc does: `cc` may pick an SDK that its linker cannot read.
        let sdk = stdout(Command::new("xcrun").args(["--sdk", "macosx", "--show-sdk-path"]));
        if let Ok(sdk) = sdk {
            cc.env("SDKROOT", sdk.trim_end());
        }
    }
    let done = cc.output().context("cc")?;
    let mut output = String::from_utf8_lossy(&done.stdout).into_owned();
    output.push_str(&String::from_utf8_lossy(&done.stderr));
    if done.status.success() {
        eprint!("{output}");
        // A new file, as macOS kills a program that is overwritten in place.
        fs::rename(&part, out).with_context(|| out.display().to_string())?;
        return Ok(Linked::Done);
    }
    let _ = fs::remove_file(&part);
    if UNDEFINED.iter().any(|u| output.contains(u)) {
        return Ok(Linked::UndefinedSymbols(output));
    }
    let code = done.status.code().unwrap_or(1);
    Ok(Linked::Failed { code, output })
}

fn read_record(file: &Path) -> Result<Vec<Json>> {
    let bytes = fs::read(file).with_context(|| file.display().to_string())?;
    serde_json::from_slice(&bytes).with_context(|| file.display().to_string())
}

/// Deletes the inputs that no record names any more.
pub fn remove_unused_inputs(dir: &Path) -> Result<()> {
    if !dir.join("in").is_dir() {
        return Ok(()); // no link was recorded yet
    }
    let mut used = BTreeSet::new();
    for file in fs::read_dir(dir.join("links"))? {
        let file = file?.path();
        if file.extension().is_some_and(|e| e == "json") {
            let entries = read_record(&file)?;
            used.extend(
                entries
                    .iter()
                    .filter_map(|e| e["input"].as_str().map(OsString::from)),
            );
        }
    }
    for input in fs::read_dir(dir.join("in"))? {
        let input = input?;
        if !used.contains(&input.file_name()) {
            fs::remove_file(input.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("speedup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn text(path: &Path) -> String {
        path.display().to_string()
    }

    /// As rustc writes arguments into a response file.
    fn escaped(arg: &str) -> String {
        arg.replace('\\', "\\\\").replace(' ', "\\ ")
    }

    /// What was recorded when `out` was linked.
    fn entries(dir: &Path, out: &Path) -> Vec<Json> {
        let id = captured_id(out).unwrap().unwrap();
        let record = fs::read(dir.join("links").join(format!("{id}.json"))).unwrap();
        serde_json::from_slice(&record).unwrap()
    }

    fn inputs(dir: &Path) -> Vec<String> {
        let files = fs::read_dir(dir.join("in")).unwrap();
        let mut names: Vec<_> = files
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn response_files_and_prefixed_paths_are_recorded() {
        let dir = scratch("response");
        let (object, list) = (dir.join("a b.o"), dir.join("list"));
        fs::write(&object, "object").unwrap();
        fs::write(&list, "symbols").unwrap();
        let lines = [
            "-o".to_string(),
            text(&dir.join("app-0123")),
            text(&object),
            "-Wl,-exported_symbols_list".to_string(),
            format!("-Wl,{}", text(&list)),
            "-L".to_string(),
            text(&dir),
            format!("-L{}", text(&dir)),
        ];
        let response = dir.join("args");
        fs::write(&response, lines.map(|l| escaped(&l)).join("\n")).unwrap();
        let capture = dir.join("capture");

        record(&[format!("@{}", text(&response))], &capture).unwrap();

        let names = inputs(&capture);
        assert_eq!(names.len(), 2);
        let stored = |end: &str| names.iter().find(|n| n.ends_with(end)).unwrap();
        assert_eq!(
            entries(&capture, &dir.join("app-0123")),
            [
                json!({"arg": "-o"}),
                json!({"output": true}),
                json!({"input": stored("-a b.o"), "prefix": ""}),
                json!({"arg": "-Wl,-exported_symbols_list"}),
                json!({"input": stored("-list"), "prefix": "-Wl,"}),
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_linker_of_rust_there_is_not_recorded() {
        let dir = scratch("rust-lld");
        let capture = dir.join("capture");
        let recorded = |options: &[&str]| {
            let mut args = vec!["-o".to_string(), text(&dir.join("app"))];
            args.extend(options.iter().map(|option| option.to_string()));
            record(&args, &capture).unwrap();
            let entries = entries(&capture, &dir.join("app")).split_off(2);
            let args = entries
                .iter()
                .map(|e| e["arg"].as_str().unwrap().to_string());
            args.collect::<Vec<_>>()
        };
        let folder = "-B/rust/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld";
        assert_eq!(recorded(&["-fuse-ld=lld", folder, "-m64"]), ["-m64"]);
        // The choice of the project.
        let own = ["-fuse-ld=lld", "-B/opt/tools"];
        assert_eq!(recorded(&own), own);
        assert_eq!(recorded(&["-fuse-ld=mold", folder]), ["-fuse-ld=mold"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn static_libraries_found_by_folder_become_inputs() {
        let dir = scratch("static");
        let (first, second) = (dir.join("first"), dir.join("second"));
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("libz1.a"), "archive").unwrap();
        let capture = dir.join("capture");
        let args = [
            "-o".into(),
            text(&dir.join("app")),
            "-lz1".into(),
            "-lSystem".into(),
            "-L".into(),
            text(&first),
            format!("-L{}", text(&second)),
        ];

        record(&args, &capture).unwrap();

        let names = inputs(&capture);
        assert_eq!(names.len(), 1);
        assert!(names[0].ends_with("-libz1.a"));
        assert_eq!(
            entries(&capture, &dir.join("app"))[2..],
            [
                json!({"input": names[0], "prefix": ""}),
                json!({"arg": "-lSystem"}),
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn same_name_with_new_content_gets_a_new_input() {
        let dir = scratch("content");
        let object = dir.join("a.o");
        let capture = dir.join("capture");
        let args = ["-o".into(), text(&dir.join("app")), text(&object)];
        let recorded = |content: &str| {
            fs::write(&object, content).unwrap();
            record(&args, &capture).unwrap();
            entries(&capture, &dir.join("app"))[2]["input"].clone()
        };

        let old = recorded("aaaa");
        let new = recorded("bbbb");

        assert_ne!(old, new);
        assert_eq!(inputs(&capture).len(), 2);
        remove_unused_inputs(&capture).unwrap();
        assert_eq!(inputs(&capture), [new.as_str().unwrap()]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn marker_names_the_link() {
        let dir = scratch("marker");
        let (out, other) = (dir.join("app"), dir.join("other"));
        let same_name = dir.join("variant").join("app");
        fs::create_dir_all(dir.join("variant")).unwrap();
        fs::write(&other, "ordinary").unwrap();

        record(&["-o".into(), text(&out)], &dir.join("capture")).unwrap();
        record(&["-o".into(), text(&same_name)], &dir.join("capture")).unwrap();

        let id = captured_id(&out).unwrap().unwrap();
        assert!(id.starts_with("app-"), "{id}");
        assert_ne!(captured_id(&same_name).unwrap(), Some(id));
        assert_eq!(captured_id(&other).unwrap(), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nothing_recorded_means_nothing_to_remove() {
        let dir = scratch("empty");
        remove_unused_inputs(&dir).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replay_links_with_the_local_compiler() {
        let dir = scratch("replay");
        let (source, out) = (dir.join("main.c"), dir.join("app"));
        let capture = dir.join("capture");
        let linked = |code: &str| {
            fs::write(&source, code).unwrap();
            record(&["-o".into(), text(&out), text(&source)], &capture).unwrap();
            let id = captured_id(&out).unwrap().unwrap();
            replay(&capture, &id, &out).unwrap()
        };

        assert!(matches!(
            linked("int main(void) { return 0; }"),
            Linked::Done
        ));
        assert!(Command::new(&out).status().unwrap().success());
        let missing = linked("int gone(void); int main(void) { return gone(); }");
        assert!(matches!(missing, Linked::UndefinedSymbols(o) if o.contains("gone")));
        let broken = linked("not C");
        assert!(
            matches!(broken, Linked::Failed { code, output } if code != 0 && !output.is_empty())
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
