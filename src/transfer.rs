//! Moving a run to another machine: pack the plan, the done units and the
//! notes into one bundle, unpack them into another checkout. Secret names
//! travel, values never do. Nothing here starts anything or uses a network.

use crate::env::Vars;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Serialize, Deserialize)]
pub struct Bundle {
    pub version: u32,
    /// Where the scope was, so unpack can rewrite it.
    pub scope: String,
    /// The plan file, relative to the scope when it lives there.
    pub plan: String,
    pub plan_text: String,
    pub vars: Vars,
    pub done: Vec<String>,
    /// Note file name and text, as kept under the scope state folder.
    pub notes: Vec<(String, String)>,
    pub fronts: Option<String>,
    pub remote: String,
    pub branch: String,
    pub commit: String,
    /// Names only.
    pub secrets: Vec<String>,
    /// House name and the command it runs, so unpack can look for it.
    pub houses: Vec<(String, Vec<String>)>,
}

pub struct Report {
    pub lines: Vec<String>,
}

impl Report {
    pub fn print(&self) {
        let mut out = std::io::stdout().lock();
        for line in &self.lines {
            let _ = std::io::Write::write_all(&mut out, line.as_bytes());
            let _ = std::io::Write::write_all(&mut out, &[10]);
        }
    }
}

fn refuse_inside_unit() -> Result<(), String> {
    match std::env::var_os("H1_UNIT") {
        Some(v) if !v.is_empty() => Err("pack and unpack do not run inside a unit".into()),
        _ => Ok(()),
    }
}

fn git(scope: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(scope)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The daemon record: plan file, vars, done units, hosted pids, digest.
struct Record {
    plan: Option<(PathBuf, Vars)>,
    done: Vec<String>,
    hosted: usize,
}

fn record(scope: &Path) -> Record {
    let state = crate::scope::state_dir(scope);
    let text = crate::outbox::recover(&state.join("events")).state;
    let value: serde_json::Value = text
        .as_deref()
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(serde_json::Value::Null);
    let plan = value["plan"].as_array().and_then(|pair| {
        let path = pair.first()?.as_str()?;
        let vars: Vars = serde_json::from_value(pair.get(1)?.clone()).ok()?;
        Some((PathBuf::from(path), vars))
    });
    let done = value["done"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let hosted = value["hosted"].as_array().map_or(0, |l| l.len());
    Record { plan, done, hosted }
}

fn build(scope: &Path, file: &Path, vars: &Vars) -> Result<crate::plan::Plan, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let process: Vars = std::env::vars().collect();
    let (mut plan, _) = crate::plan::build(crate::plan::Input {
        file,
        text: &text,
        scope,
        process: &process,
        vars,
        probe: false,
    })
    .map_err(|problems| format!("the plan does not build: {}", problems.join("; ")))?;
    // Best effort: opening the kept store lets the secret scan see values.
    let _ = plan.unlock_kept();
    Ok(plan)
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let temp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&temp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()))
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn pack(scope: &Path, out: Option<&Path>, dirty: bool) -> Result<Report, String> {
    refuse_inside_unit()?;
    let out = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| scope.join("h1-transfer.json"));
    if !dirty && let Some(status) = git(scope, &["status", "--porcelain"]) {
        let out_rel = out
            .strip_prefix(scope)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let changed: Vec<&str> = status
            .lines()
            .filter(|line| line.len() > 3 && line[3..] != out_rel)
            .collect();
        if !changed.is_empty() {
            return Err(format!(
                "the work tree has uncommitted changes ({}); code travels by git, commit first or pass --dirty",
                changed.join(", ")
            ));
        }
    }
    let record = record(scope);
    let (file, vars) = match record.plan {
        Some(pair) => pair,
        None if scope.join("h1.bp").exists() => (scope.join("h1.bp"), Vars::new()),
        None => return Err("no plan is recorded for this scope; run h1 up first".into()),
    };
    let plan = build(scope, &file, &vars)?;
    let plan_text =
        std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let state = crate::scope::state_dir(scope);
    let mut notes = Vec::new();
    if let Ok(entries) = std::fs::read_dir(state.join("notes")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".md")
                && let Ok(text) = std::fs::read_to_string(entry.path())
            {
                notes.push((name, text));
            }
        }
    }
    notes.sort();
    let fronts = std::fs::read_to_string(scope.join("h1.fronts.json")).ok();
    let mut names: BTreeSet<String> = BTreeSet::new();
    names.extend(plan.locked.iter().cloned());
    names.extend(plan.granted.keys().cloned());
    for house in &plan.houses {
        names.extend(house.secrets.iter().cloned());
    }
    for mcp in &plan.mcps {
        names.extend(mcp.secrets.iter().cloned());
    }
    // Every value that must not travel: what the plan holds, what it was
    // granted, and what this process has under a secret name.
    let mut values: Vec<String> = plan.secrets.clone();
    values.extend(plan.granted.values().cloned());
    for name in &names {
        if let Ok(value) = std::env::var(name) {
            values.push(value);
        }
    }
    values.retain(|v| v.len() >= 4);
    let carries = |text: &str| values.iter().any(|v| text.contains(v.as_str()));
    for (what, text) in [
        ("the plan file", plan_text.as_str()),
        ("the fronts file", fronts.as_deref().unwrap_or("")),
    ] {
        if carries(text) {
            return Err(format!("a secret value is in {what}; refusing to pack"));
        }
    }
    if vars.values().any(|v| carries(v)) {
        return Err("a --var value is a secret value; refusing to pack".into());
    }
    if notes.iter().any(|(_, text)| carries(text)) {
        return Err("a secret value is in a unit note; refusing to pack".into());
    }
    let plan_rel = file
        .strip_prefix(scope)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            file.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "h1.bp".into())
        });
    let houses = plan
        .houses
        .iter()
        .map(|h| {
            let argv = if h.acp.is_empty() { &h.run } else { &h.acp };
            (h.name.clone(), argv.clone())
        })
        .collect();
    let bundle = Bundle {
        version: 1,
        scope: scope.to_string_lossy().into_owned(),
        plan: plan_rel,
        plan_text,
        vars,
        done: record.done.clone(),
        notes: notes.clone(),
        fronts,
        remote: git(scope, &["remote", "get-url", "origin"]).unwrap_or_default(),
        branch: git(scope, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default(),
        commit: git(scope, &["rev-parse", "HEAD"]).unwrap_or_default(),
        secrets: names.into_iter().collect(),
        houses,
    };
    let text = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
    if carries(&text) {
        return Err("a secret value would be written into the bundle; refusing".into());
    }
    write_private(&out, &text)?;
    let mut lines = vec![format!("packed {} for {}", out.display(), bundle.scope)];
    lines.push(format!(
        "done units travel as done: {}",
        if bundle.done.is_empty() {
            "none".into()
        } else {
            bundle.done.join(", ")
        }
    ));
    let mut started: Vec<String> = Vec::new();
    for (name, _) in &notes {
        if name.ends_with(".done.md") {
            continue;
        }
        if let Some(unit) = name
            .strip_suffix(".md")
            .and_then(|stem| stem.rsplit_once('-'))
            .map(|(unit, _)| unit.to_owned())
            && !bundle.done.contains(&unit)
            && !started.contains(&unit)
        {
            started.push(unit);
        }
    }
    if !started.is_empty() || record.hosted > 0 {
        lines.push(format!(
            "in progress and will start over there: {}",
            if started.is_empty() {
                format!("{} hosted processes", record.hosted)
            } else {
                started.join(", ")
            }
        ));
    }
    if !bundle.secrets.is_empty() {
        lines.push(format!(
            "secret names only, set them there: {}",
            bundle.secrets.join(", ")
        ));
    }
    Ok(Report { lines })
}

fn found(dir: &Path, command: &str) -> bool {
    if command.contains('/') {
        return dir.join(command).exists() || Path::new(command).exists();
    }
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|p| p.join(command).exists()))
        .unwrap_or(false)
}

fn quoted(text: &str) -> String {
    let safe = text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_./:=@-".contains(c));
    if safe && !text.is_empty() {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', ""))
    }
}

/// A bundle is a file that was carried between machines: what it names must
/// stay inside the checkout and the scope's notes folder.
fn check_names(bundle: &Bundle) -> Result<(), String> {
    if bundle.scope.is_empty() {
        return Err("the bundle names no scope".into());
    }
    let inside = Path::new(&bundle.plan)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !inside || Path::new(&bundle.plan).file_name().is_none() {
        return Err(format!(
            "the bundle's plan path {:?} leaves the checkout; refusing to unpack",
            bundle.plan
        ));
    }
    for (name, _) in &bundle.notes {
        if Path::new(name).file_name() != Some(std::ffi::OsStr::new(name)) {
            return Err(format!(
                "the bundle's note name {name:?} is not a file name; refusing to unpack"
            ));
        }
    }
    Ok(())
}

pub fn unpack(file: &Path, dir: &Path) -> Result<Report, String> {
    refuse_inside_unit()?;
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let bundle: Bundle = serde_json::from_str(&text)
        .map_err(|e| format!("{}: not a bundle: {e}", file.display()))?;
    if bundle.version != 1 {
        return Err(format!(
            "bundle version {} is not understood",
            bundle.version
        ));
    }
    check_names(&bundle)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let here = dir.to_string_lossy().into_owned();
    let rewrite = |text: &str| text.replace(&bundle.scope, &here);
    let mut lines = Vec::new();
    if !bundle.commit.is_empty() {
        let present = git(&dir, &["cat-file", "-e", &format!("{}^", bundle.commit)]).is_some()
            || git(&dir, &["rev-parse", "--verify", "-q", &bundle.commit]).is_some();
        if !present {
            lines.push(format!(
                "missing here: commit {} ({} {}) is not in this checkout; fetch it first",
                bundle.commit, bundle.remote, bundle.branch
            ));
        }
    }
    let plan_path = dir.join(&bundle.plan);
    if let Some(parent) = plan_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let plan_text = rewrite(&bundle.plan_text);
    // A plan already here and different is renamed, not written over.
    if std::fs::read(&plan_path).is_ok_and(|old| old != plan_text.as_bytes()) {
        let mut aside = plan_path.clone().into_os_string();
        aside.push(".before-unpack");
        let mut n = 0;
        while Path::new(&aside).symlink_metadata().is_ok() {
            n += 1;
            aside = plan_path.clone().into_os_string();
            aside.push(format!(".before-unpack-{n}"));
        }
        std::fs::rename(&plan_path, &aside).map_err(|e| format!("{}: {e}", plan_path.display()))?;
        lines.push(format!(
            "the plan that was here is now {}",
            Path::new(&aside).display()
        ));
    }
    std::fs::write(&plan_path, plan_text).map_err(|e| format!("{}: {e}", plan_path.display()))?;
    lines.push(format!("plan restored at {}", plan_path.display()));
    if let Some(fronts) = &bundle.fronts {
        let path = dir.join("h1.fronts.json");
        if path.exists() {
            lines.push("fronts file already here; kept the one in this checkout".into());
        } else {
            std::fs::write(&path, rewrite(fronts))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            lines.push("fronts file restored".into());
        }
    }
    let state = crate::scope::state_dir(&dir);
    for (name, note) in &bundle.notes {
        write_private(&state.join("notes").join(name), &rewrite(note))?;
    }
    if !bundle.notes.is_empty() {
        lines.push(format!("{} note files handed back", bundle.notes.len()));
    }
    let vars: Vars = bundle
        .vars
        .iter()
        .map(|(k, v)| (k.clone(), rewrite(v)))
        .collect();
    // Seed the daemon record with the done units only: plan stays null, so
    // nothing resumes by itself. The daemon carries them into the `h1 up`
    // printed below when its digest matches. Files only; starts nothing.
    let digest = build(&dir, &plan_path, &vars)
        .map(|plan| plan.digest)
        .unwrap_or_default();
    let record = serde_json::json!({
        "plan": null,
        "done": bundle.done,
        "hosted": [],
        "digest": digest,
    });
    let events = state.join("events");
    std::fs::create_dir_all(&events).map_err(|e| format!("{}: {e}", events.display()))?;
    let (outbox, _) = crate::outbox::Outbox::start(&events, Box::new(Vec::new))
        .map_err(|e| format!("{}: {e}", events.display()))?;
    let sender = outbox.sender();
    let _ = sender.send(crate::outbox::Msg::State(record.to_string()));
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = sender.send(crate::outbox::Msg::Sync(tx));
    let _ = rx.recv();
    outbox.close();
    for name in &bundle.secrets {
        if std::env::var_os(name).is_none() {
            lines.push(format!("missing here: secret {name} is not set"));
        }
    }
    for (house, argv) in &bundle.houses {
        if let Some(command) = argv.first()
            && !found(&dir, command)
        {
            lines.push(format!(
                "missing here: house {house} command {command} was not found"
            ));
        }
    }
    lines.push(format!(
        "done units will be skipped: {}",
        if bundle.done.is_empty() {
            "none".into()
        } else {
            bundle.done.join(", ")
        }
    ));
    let mut up = format!("cd {} && h1 up {}", quoted(&here), quoted(&bundle.plan));
    for (key, value) in &vars {
        up.push_str(&format!(" --var {}", quoted(&format!("{key}={value}"))));
    }
    lines.push("nothing was started; run:".into());
    lines.push(format!("  {up}"));
    Ok(Report { lines })
}
