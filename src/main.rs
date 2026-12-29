mod apply;
mod build;
mod candidates;
mod capture;
mod cli;
mod command_line;
mod interface;
mod measure;
mod project;
mod remote;
mod rlib;
mod search;
mod serve;
mod settings;
mod wrapper;
mod zig;

use anyhow::{Result, bail};
use candidates::Candidate;
use cli::{Action, Goal, Opts};
use project::Project;
use search::{Rules, Sample, gain};
use serde_json::json;
use settings::Setting;
use std::path::Path;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let first = args.first().map(Path::new);
    let is_rustc = first
        .and_then(Path::file_stem)
        .is_some_and(|n| n == "rustc");
    let is_link = !is_rustc && first.is_some_and(|a| a != Path::new("speedup"));
    if is_rustc && std::env::var_os(wrapper::LOG).is_some() {
        wrapper::main(args);
    }
    if first == Some(Path::new(zig::COMMAND)) {
        zig::main(&args[1..]);
    }
    if is_link && std::env::var_os(capture::DIR).is_some() {
        capture::main(args);
    }
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match cli::parse(std::env::args().skip(1))? {
        Action::Print(text) => print!("{text}"),
        Action::Apply => {
            let project = Project::find(None)?;
            write(&project.root, &apply::load(&project.root)?)?;
        }
        Action::Build(args) => std::process::exit(build::run(&args)?),
        Action::Run(opts) => tune(&opts)?,
        Action::RemoteCheck(request) => serve::check(&request)?,
        Action::RemoteForget { dir } => serve::forget(&dir)?,
        Action::RemoteBuild(request) => serve::build(&request)?,
    }
    Ok(())
}

fn write(root: &Path, settings: &[Setting]) -> Result<()> {
    let changed = apply::apply(root, settings)?;
    if changed.is_empty() {
        eprintln!("Nothing to change.");
    }
    for path in changed {
        eprintln!("Updated {}", path.display());
    }
    Ok(())
}

fn row(name: &str, s: &Sample, base: Option<&Sample>) {
    let pct = |old: f64, new: f64| format!("{:+.0}%", -gain(old, new));
    let (e, c) = match base {
        Some(b) => (pct(1.0, s.ratio()), pct(b.cold, s.cold)),
        None => Default::default(),
    };
    eprintln!(
        "  {name:<18} {:>8.2}s {e:>6} {:>8.1}s {c:>6}",
        s.edit(),
        s.cold
    );
}

fn tune(opts: &Opts) -> Result<()> {
    let project = Project::find(opts.edit.as_deref())?;
    let found = candidates::candidates(&project, opts.mode, &opts.only);
    for id in &opts.only {
        let known =
            found.list.iter().any(|c| c.id == id) || found.skipped.iter().any(|s| s.0 == id);
        if !known {
            bail!("unknown setting `{id}` in --only (or not available for this mode and platform)");
        }
    }
    for (id, why) in &found.skipped {
        eprintln!("Not trying {id}: {why}");
    }
    if found.list.is_empty() {
        bail!("no settings left to try");
    }

    let mut lab = measure::Lab::new(&project, opts)?;
    eprintln!("Warming up...");
    let file = lab.warm_up(&project.edit_files)?;
    let mut base = lab.baseline()?;
    let each = base.cold + base.edit() * (opts.runs + 1) as f64 * 2.0;
    eprintln!(
        "Editing {}. {} settings to try, then combinations: at least {:.0} min.\n",
        file.display(),
        found.list.len(),
        (each * (found.list.len() + 2) as f64 / 60.0).ceil()
    );
    eprintln!("  {:<18} {:>9} {:>6} {:>9}", "", "edit", "", "clean");
    row("current", &base, None);

    let mut tried: Vec<(Candidate, Sample)> = Vec::new();
    for c in found.list {
        match lab.measure(std::slice::from_ref(&c)) {
            Ok(s) => {
                row(c.id, &s, Some(&base));
                tried.push((c, s));
            }
            Err(e) => eprintln!("  {:<18} does not work here: {e:#}", c.id),
        }
    }

    // Clean builds drift too: average one from before and one from after.
    base.cold = (base.cold + lab.clean_build("try", &[])?) / 2.0;
    row("current again", &base, None);

    let rules = Rules {
        goal: opts.goal,
        min_gain: opts.min_gain,
    };
    let mut chosen = rules.combine(&base, &tried, |set| {
        let name = set.iter().map(|c| c.id).collect::<Vec<_>>().join(" + ");
        Ok(match lab.measure(set) {
            Ok(s) => {
                eprintln!("  {name}");
                row("", &s, Some(&base));
                Some(s)
            }
            Err(e) => {
                eprintln!("  {name} does not work here: {e:#}");
                None
            }
        })
    })?;
    // Picking the best of many noisy numbers flatters the winner, so the
    // reported result comes from a fresh head-to-head run.
    let mut verified = None;
    if !chosen.is_empty() {
        eprintln!("\nChecking the result against your current settings...");
        let mut a = base.clone();
        a.cold = lab.clean_build("base", &[])?;
        let b = lab.measure(&chosen)?;
        a.edits = b.base.clone();
        a.base = b.base.clone();
        row("current", &a, None);
        row("chosen", &b, Some(&a));
        if rules.is_better(&a, &b) {
            verified = Some((a, b));
        } else {
            eprintln!("The gain did not hold up in the second measurement.");
            chosen.clear();
        }
    }
    drop(lab);

    let settings: Vec<Setting> = chosen.iter().flat_map(|c| c.settings.clone()).collect();
    let times = |s: &Sample| json!({"edit": s.edit(), "clean": s.cold, "edit_runs": s.edits});
    let result = json!({
        "edited_file": file,
        "baseline": times(&base),
        "tried": tried.iter().map(|(c, s)| json!({"id": c.id, "times": times(s)})).collect::<Vec<_>>(),
        "chosen": chosen.iter().map(|c| c.id).collect::<Vec<_>>(),
        "verified": verified.as_ref().map(|(a, b)| json!({"before": times(a), "after": times(b)})),
        "settings": settings.iter().map(Setting::to_json).collect::<Vec<_>>(),
    });
    apply::save(&project.root, &result)?;
    if opts.json {
        println!("{result:#}");
    }

    let Some((a, b)) = verified else {
        eprintln!("\nNo setting made a difference large and consistent enough to recommend.");
        return Ok(());
    };
    eprintln!("\nResult");
    let line = |what: &str, old: f64, new: f64| {
        eprintln!(
            "  {what:<22} {old:.2}s -> {new:.2}s ({:+.0}%)",
            -gain(old, new)
        );
    };
    // The typical per-edit gain, which can differ from that of the two medians.
    line("rebuild after an edit", a.edit(), a.edit() * b.ratio());
    line("clean build (1 run)", a.cold, b.cold);
    eprintln!("\nWhat you give up");
    for c in &chosen {
        eprintln!("  {}: {}", c.id, c.tradeoff);
    }
    if opts.goal == Goal::Cold {
        eprintln!("\nClean builds are timed once per setting, so small gains are uncertain.");
    }
    eprintln!("\n{}", apply::snippet(&settings)?);
    if opts.apply {
        write(&project.root, &settings)?;
    } else {
        eprintln!("Run `cargo speedup apply` to write this to your project.");
    }
    Ok(())
}
