//! Times real builds in a throwaway copy of the workspace.

use crate::candidates::Candidate;
use crate::cli::Opts;
use crate::project::{Project, cargo};
use crate::search::Sample;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

pub struct Lab<'a> {
    opts: &'a Opts,
    rel_cwd: &'a Path,
    dir: PathBuf,
    edit_file: PathBuf,
    original: String,
    edits: u64,
    _lock: fs::File,
}

struct Build {
    secs: f64,
    rebuilt: bool,
}

impl<'a> Lab<'a> {
    /// The copy lives inside the workspace so that it is on the same disk and
    /// still sees parent `.cargo/config.toml`, `rust-toolchain.toml` and git.
    pub fn new(p: &'a Project, opts: &'a Opts) -> Result<Self> {
        let target = p.root.join("target");
        fs::create_dir_all(&target)?;
        let lock = fs::File::create(target.join("cargo-speedup.lock"))?;
        if lock.try_lock().is_err() {
            bail!("another cargo-speedup is running in this workspace");
        }
        let dir = target.join("cargo-speedup");
        if dir.exists() {
            fs::remove_dir_all(&dir)?; // left over from an interrupted run
        }
        let lab = Self {
            opts,
            rel_cwd: &p.rel_cwd,
            edit_file: PathBuf::new(),
            original: String::new(),
            edits: 0,
            _lock: lock,
            dir,
        };
        copy_dir(&p.root, &lab.ws(), true).context("could not copy the workspace")?;
        Ok(lab)
    }

    fn ws(&self) -> PathBuf {
        self.dir.join("ws")
    }

    fn target(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn command(&self) -> Command {
        let mut cmd = cargo();
        cmd.current_dir(self.ws().join(self.rel_cwd))
            // A shared cache would make every build after the first look fast.
            .env("RUSTC_WRAPPER", "")
            .env("RUSTC_WORKSPACE_WRAPPER", "")
            .env("CARGO_TERM_QUIET", "false")
            .env("CARGO_TERM_COLOR", "never");
        cmd
    }

    fn build(&self, name: &str, set: &[Candidate]) -> Result<Build> {
        let target = self.target(name);
        let mut cmd = self.command();
        cmd.args(self.opts.mode.args())
            .arg("--target-dir")
            .arg(&target)
            .env("CARGO_BUILD_BUILD_DIR", &target);
        for s in set.iter().flat_map(|c| &c.settings) {
            cmd.arg("--config").arg(s.cli_arg());
        }
        cmd.args(&self.opts.cargo_args);
        let start = Instant::now();
        let out = cmd.output().context("could not run cargo")?;
        let secs = start.elapsed().as_secs_f64();
        let log = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            let lines: Vec<_> = log.lines().collect();
            bail!(
                "build failed:\n{}",
                lines[lines.len().saturating_sub(15)..].join("\n")
            );
        }
        let rebuilt = log.lines().any(|l| {
            let l = l.trim_start();
            l.starts_with("Compiling ") || l.starts_with("Checking ")
        });
        Ok(Build { secs, rebuilt })
    }

    /// Change the body of a function that really ends up in the binary.
    fn edit(&mut self) -> Result<()> {
        self.edits += 1;
        let text = format!(
            "{}\nfn __cargo_speedup_edit() -> u64 {{ {} }}\n\
             #[used]\nstatic __CARGO_SPEEDUP_EDIT: fn() -> u64 = __cargo_speedup_edit;\n",
            self.original, self.edits
        );
        fs::write(self.ws().join(&self.edit_file), text)?;
        Ok(())
    }

    /// Untimed first build. Fills the disk cache, which would otherwise count
    /// against the baseline, and finds a file whose edit triggers a rebuild.
    pub fn warm_up(&mut self, files: &[PathBuf]) -> Result<PathBuf> {
        // Offline is fine if everything is cached; the build will tell.
        let _ = self.command().arg("fetch").output();
        self.build("base", &[])
            .context("your project does not build as it is")?;
        for file in files {
            let path = self.ws().join(file);
            let Ok(original) = fs::read_to_string(&path) else {
                continue;
            };
            self.edit_file = file.clone();
            self.original = original;
            self.edit()?;
            if self.build("base", &[]).is_ok_and(|b| b.rebuilt) {
                return Ok(file.clone());
            }
            fs::write(&path, &self.original)?;
        }
        bail!("no file found whose edit triggers a rebuild; name one with --edit")
    }

    /// The current settings. Leaves their build in place for `measure`.
    pub fn baseline(&mut self) -> Result<Sample> {
        let cold = self.clean_build("base", &[])?;
        self.timed_edit("base", &[])?; // the first incremental rebuild is atypical
        let edits = (0..self.opts.runs)
            .map(|_| self.timed_edit("base", &[]))
            .collect::<Result<Vec<_>>>()?;
        Ok(Sample {
            cold,
            base: edits.clone(),
            edits,
        })
    }

    pub fn clean_build(&self, name: &str, set: &[Candidate]) -> Result<f64> {
        self.discard(name)?;
        Ok(self.build(name, set)?.secs)
    }

    /// Time `set` and the current settings in turns, on the same edits.
    pub fn measure(&mut self, set: &[Candidate]) -> Result<Sample> {
        let cold = self.clean_build("try", set)?;
        let mut s = Sample {
            cold,
            edits: vec![],
            base: vec![],
        };
        for round in 0..=self.opts.runs {
            self.edit()?;
            let (new, base);
            if round % 2 == 0 {
                base = self.rebuild("base", &[])?;
                new = self.rebuild("try", set)?;
            } else {
                new = self.rebuild("try", set)?;
                base = self.rebuild("base", &[])?;
            }
            if round > 0 {
                s.edits.push(new);
                s.base.push(base);
            }
        }
        Ok(s)
    }

    fn timed_edit(&mut self, name: &str, set: &[Candidate]) -> Result<f64> {
        self.edit()?;
        self.rebuild(name, set)
    }

    fn rebuild(&self, name: &str, set: &[Candidate]) -> Result<f64> {
        let b = self.build(name, set)?;
        if !b.rebuilt {
            bail!("an edit did not trigger a rebuild");
        }
        Ok(b.secs)
    }

    pub fn discard(&self, name: &str) -> Result<()> {
        let dir = self.target(name);
        if dir.exists() {
            fs::remove_dir_all(dir)?;
        }
        Ok(())
    }
}

impl Drop for Lab<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn copy_dir(from: &Path, to: &Path, top: bool) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let name = entry.file_name();
        // The top-level .cargo is still found, because the copy is below it;
        // copying it too would apply list settings such as rustflags twice.
        if name == ".git" || (top && (name == ".cargo" || name == "target")) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            copy_symlink(&src, &dst)?;
        } else if kind.is_dir() {
            // Build output of nested projects.
            if !src.join("CACHEDIR.TAG").exists() {
                copy_dir(&src, &dst, false)?;
            }
        } else if kind.is_file() {
            fs::copy(&src, &dst).with_context(|| src.display().to_string())?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> Result<()> {
    Ok(std::os::unix::fs::symlink(fs::read_link(src)?, dst)?)
}

#[cfg(not(unix))]
fn copy_symlink(src: &Path, dst: &Path) -> Result<()> {
    if src.is_dir() {
        copy_dir(src, dst, false)
    } else {
        fs::copy(src, dst)?;
        Ok(())
    }
}
