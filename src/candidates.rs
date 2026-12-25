//! The settings worth trying, and what each one costs you.

use crate::cli::Mode;
use crate::project::Project;
use crate::settings::{File, Setting};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: &'static str,
    /// What you give up by using it.
    pub tradeoff: &'static str,
    /// At most one candidate per group is chosen. Within a group, candidates
    /// are listed from the smallest tradeoff to the largest.
    pub group: &'static str,
    /// Ids that make this candidate pointless.
    pub conflicts: &'static [&'static str],
    pub settings: Vec<Setting>,
}

pub struct Candidates {
    pub list: Vec<Candidate>,
    /// (id, why it is not tried)
    pub skipped: Vec<(&'static str, String)>,
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d: PathBuf| {
            d.join(program).is_file() || d.join(format!("{program}.exe")).is_file()
        })
    })
}

/// Where extra rustflags must go so that the user's own are kept. Cargo uses
/// only one source: environment, then `target.*`, then `build`.
fn rustflags_path(p: &Project) -> Result<Vec<String>, String> {
    for var in [
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
    ] {
        if std::env::var_os(var).is_some() {
            return Err(format!("{var} is set and overrides or hides config files"));
        }
    }
    let mut in_target = false;
    let mut in_cfg = false;
    let mut in_build = false;
    for c in &p.configs {
        if let Some(targets) = c.get("target").and_then(|t| t.as_table_like()) {
            for (name, t) in targets.iter() {
                let Some(flags) = t.get("rustflags") else {
                    continue;
                };
                if name.starts_with("cfg(") {
                    in_cfg = true;
                } else if name == p.host {
                    if !flags.is_array() {
                        return Err("your rustflags are a string; make them an array".into());
                    }
                    in_target = true;
                }
            }
        }
        if let Some(flags) = c.get("build").and_then(|b| b.get("rustflags")) {
            if !flags.is_array() {
                return Err("your rustflags are a string; make them an array".into());
            }
            in_build = true;
        }
    }
    if in_build && in_cfg && !in_target {
        // Which of the two Cargo uses depends on whether the cfg matches.
        return Err("your rustflags are split between `build` and `target.'cfg(..)'`".into());
    }
    Ok(if in_build && !in_target {
        vec!["build".into(), "rustflags".into()]
    } else {
        vec!["target".into(), p.host.clone(), "rustflags".into()]
    })
}

pub fn candidates(p: &Project, mode: Mode, only: &[String]) -> Candidates {
    let mut list = Vec::new();
    let mut skipped: Vec<(&'static str, String)> = Vec::new();
    let dev = |path: &[&str], value| {
        let path: Vec<&str> = ["profile", "dev"].iter().chain(path).copied().collect();
        vec![Setting::new(File::Manifest, &path, value)]
    };
    let mut add = |id, group, conflicts, tradeoff, settings| {
        list.push(Candidate {
            id,
            tradeoff,
            group,
            conflicts,
            settings,
        });
    };

    if mode != Mode::Check {
        add(
            "deps-no-debug",
            "deps-debug",
            &["no-debug"],
            "no line numbers or variables inside dependencies",
            dev(&["package", "*", "debug"], "false"),
        );
        add(
            "line-tables",
            "debug",
            &[],
            "a debugger cannot show variables; backtraces keep line numbers",
            dev(&["debug"], "\"line-tables-only\""),
        );
        add(
            "no-debug",
            "debug",
            &[],
            "no debugger support, no line numbers in backtraces",
            dev(&["debug"], "false"),
        );
        if p.host.contains("linux") {
            add(
                "split-debuginfo",
                "split",
                &["no-debug"],
                "debuginfo stays in target/, so a copied binary cannot be debugged",
                dev(&["split-debuginfo"], "\"unpacked\""),
            );
        }
    }
    add(
        "fast-macros",
        "macros",
        &[],
        "clean builds spend longer optimizing proc macros and build scripts",
        dev(&["build-override", "opt-level"], "3"),
    );

    // Everything below changes rustflags or the linker.
    let cross = std::env::var_os("CARGO_BUILD_TARGET").is_some()
        || p.configs
            .iter()
            .any(|c| c.get("build").is_some_and(|b| b.get("target").is_some()));
    let flags = if cross {
        Err("the project builds for another target".to_string())
    } else {
        rustflags_path(p)
    };
    let flag = |flags: &[String], value: &str| Setting {
        file: File::Config,
        path: flags.to_vec(),
        value: value.to_string(),
    };

    if mode != Mode::Check && p.host.contains("linux") {
        const TRADEOFF: &str = "everyone building with this config needs the linker installed";
        let already = p.configs.iter().any(|c| {
            let c = c.to_string();
            c.contains("fuse-ld") || c.contains("ld-path")
        });
        for (id, needs, value) in [
            ("mold", &["mold"][..], r#"["-Clink-arg=-fuse-ld=mold"]"#),
            (
                "wild",
                &["wild", "clang"][..],
                r#"["-Clinker=clang", "-Clink-arg=--ld-path=wild"]"#,
            ),
        ] {
            match (&flags, needs.iter().find(|n| !on_path(n))) {
                _ if already => skipped.push((id, "your config already picks a linker".into())),
                (Err(why), _) => skipped.push((id, why.clone())),
                (_, Some(missing)) => skipped.push((id, format!("`{missing}` is not installed"))),
                (Ok(path), None) => add(id, "linker", &[], TRADEOFF, vec![flag(path, value)]),
            }
        }
    }
    if mode != Mode::Check && p.host.contains("windows-msvc") {
        match &flags {
            Err(why) if cross => skipped.push(("rust-lld", why.clone())),
            _ => add(
                "rust-lld",
                "linker",
                &[],
                "a different linker from the MSVC default",
                vec![Setting::new(
                    File::Config,
                    &["target", &p.host, "linker"],
                    "\"rust-lld.exe\"",
                )],
            ),
        }
    }

    const NEEDS_NIGHTLY: &str = "needs nightly: run `cargo +nightly speedup`";
    match &flags {
        _ if !p.nightly => skipped.push(("parallel-frontend", NEEDS_NIGHTLY.into())),
        Err(why) => skipped.push(("parallel-frontend", why.clone())),
        Ok(path) => add(
            "parallel-frontend",
            "frontend",
            &[],
            "nightly only, still experimental",
            vec![flag(path, r#"["-Zthreads=8"]"#)],
        ),
    }
    if mode != Mode::Check {
        let backends = p
            .sysroot
            .join("lib/rustlib")
            .join(&p.host)
            .join("codegen-backends");
        let installed = std::fs::read_dir(backends).is_ok_and(|mut d| {
            d.any(|f| f.is_ok_and(|f| f.file_name().to_string_lossy().contains("cranelift")))
        });
        if !p.nightly {
            skipped.push(("cranelift", NEEDS_NIGHTLY.into()));
        } else if !installed {
            skipped.push((
                "cranelift",
                "run `rustup component add rustc-codegen-cranelift-preview` first".into(),
            ));
        } else {
            // In the config file, so that stable toolchains are the only ones to notice.
            add(
                "cranelift",
                "backend",
                &[],
                "nightly only; the program runs slower and some SIMD code does not build",
                vec![
                    Setting::new(File::Config, &["unstable", "codegen-backend"], "true"),
                    Setting::new(
                        File::Config,
                        &["profile", "dev", "codegen-backend"],
                        "\"cranelift\"",
                    ),
                ],
            );
        }
    }

    list.retain(|c| {
        let set = c.settings.iter().all(|s| {
            (s.file == File::Manifest && s.is_set_in(&p.manifest))
                || p.configs.iter().any(|d| s.is_set_in(d))
        });
        if set {
            skipped.push((c.id, "already set".into()));
        }
        !set
    });
    if !only.is_empty() {
        list.retain(|c| only.iter().any(|o| o == c.id));
        skipped.retain(|(id, _)| only.iter().any(|o| o == id));
    }
    Candidates { list, skipped }
}
