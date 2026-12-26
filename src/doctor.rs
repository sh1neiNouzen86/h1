//! `h1 doctor`: one report of whether a scope is all right, before a run,
//! during it and after it. Every problem comes with the command that fixes it.
//! It only reads: nothing is changed and no daemon is started.

use crate::client::{Client, info_file};
use crate::daemon::{self, Record};
use crate::env::{self, Spec, Vars};
use crate::{outbox, plan, rules, scope, secrets, units, versions};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A path or word as a shell takes it.
fn quoted(text: impl AsRef<std::ffi::OsStr>) -> String {
    let text = text.as_ref().to_string_lossy();
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:=@+-".contains(c));
    if plain {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

struct Report {
    scope: PathBuf,
    /// Goes before a command that has to run in the scope's folder.
    cd: String,
    problems: usize,
}

impl Report {
    fn ok(&self, what: impl std::fmt::Display) {
        println!("ok  {what}");
    }

    fn note(&self, what: impl std::fmt::Display) {
        println!("note  {what}");
    }

    fn missing(&mut self, what: impl std::fmt::Display, fix: impl std::fmt::Display) {
        self.problems += 1;
        println!("missing  {what}\n    fix: {fix}");
    }

    fn problem(&mut self, what: impl std::fmt::Display, fix: impl std::fmt::Display) {
        self.problems += 1;
        println!("problem  {what}\n    fix: {fix}");
    }

    /// `h1 ARGS`, to be run in the scope's folder.
    fn h1(&self, args: impl std::fmt::Display) -> String {
        format!("{}h1 {args}", self.cd)
    }
}

/// `h1 doctor [DIR]`. False when anything is missing or wrong.
pub fn run(dir: Option<&Path>) -> Result<bool, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let (dir, scope) = match dir {
        Some(dir) => {
            if !dir.is_dir() {
                return Err(format!("{} is not a folder", dir.display()));
            }
            let dir = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
            let top = scope::top(&dir);
            (dir, top)
        }
        None => {
            let scope = scope::find(&cwd);
            (scope.clone(), scope)
        }
    };
    let cd = match scope::find(&cwd) == scope {
        true => String::new(),
        false => format!("cd {} && ", quoted(&scope)),
    };
    let mut report = Report {
        scope,
        cd,
        problems: 0,
    };
    println!("scope  {}", report.scope.display());
    let state = scope::state_dir(&report.scope);
    let record = daemon::record(&state);
    project(&mut report, &dir, record.as_ref());
    folders(&mut report, &state);
    let daemon = running(&mut report, &state, record.as_ref());
    state_record(&mut report, &state, record.as_ref(), daemon);
    standing_rules(&mut report);
    disk(&mut report);
    version_store(&mut report);
    Ok(report.problems == 0)
}

/// What `h1.bp` asks for, git, and what a sandbox needs of the kernel.
fn project(report: &mut Report, dir: &Path, record: Option<&Record>) {
    let spec = Spec::for_scope(dir).unwrap_or_else(|e| {
        report.problem(
            e,
            format!(
                "correct it, or bring back an earlier one: {}, then h1 restore ID -- h1.bp",
                report.h1("log")
            ),
        );
        Spec::default()
    });
    let process: Vars = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let resolved = env::look(env::Request {
        scope: dir,
        process: &process,
        spec: &spec,
        probe: true,
    });
    let recorded = record
        .and_then(|r| r.plan.as_ref())
        .filter(|(f, _)| f.exists());
    if dir.join("h1.bp").exists() {
        report.ok("h1.bp");
    } else if let Some((file, _)) = recorded {
        report.ok(format!("plan {}", file.display()));
    } else {
        report.missing("h1.bp", format!("h1 init {} --write", quoted(dir)));
    }
    for declared in spec.tools.iter().collect::<BTreeSet<_>>() {
        let (name, _) = env::wanted(declared);
        let found = resolved.tools.get(name).is_some_and(|t| t.path.is_some());
        let bad = resolved.problems.iter().any(|p| p.contains(declared));
        if found && !bad {
            report.ok(format!("tool {declared}"));
        } else {
            report.missing(
                format!("tool {declared}"),
                format!(
                    "install {declared}, then check that this finds it: h1 tools {}",
                    quoted(name)
                ),
            );
        }
    }
    for name in spec.require.iter().collect::<BTreeSet<_>>() {
        let set = resolved
            .vars
            .get(name)
            .is_some_and(|v| !v.value.is_empty() || v.locked);
        if set {
            report.ok(format!("variable {name}"));
        } else {
            report.missing(format!("variable {name}"), format!("export {name}=VALUE"));
        }
    }
    let git = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true");
    if git {
        report.ok("git repository");
    } else {
        report.missing("git repository", format!("git init {}", quoted(dir)));
    }
    if landlock() {
        report.ok("landlock");
    } else {
        report.missing(
            "landlock",
            "boot a Linux 5.13 or newer kernel with `landlock` in its lsm= list",
        );
    }
    if user_namespaces() {
        report.ok("user namespaces");
    } else {
        let apparmor = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
        let fix = match std::fs::read_to_string(apparmor) {
            Ok(on) if on.trim() == "1" => {
                "sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0"
            }
            _ => "sudo sysctl -w user.max_user_namespaces=15000",
        };
        report.missing("user namespaces", fix);
    }
}

/// Landlock ABI version, via `landlock_create_ruleset(NULL, 0, 1)`.
#[cfg(target_os = "linux")]
fn landlock() -> bool {
    // SAFETY: syscall 444 with a null attr, size 0 and flag 1
    // (LANDLOCK_CREATE_RULESET_VERSION) only reports the ABI version.
    unsafe { libc::syscall(444, std::ptr::null::<libc::c_void>(), 0usize, 1usize) >= 1 }
}

#[cfg(not(target_os = "linux"))]
fn landlock() -> bool {
    false
}

fn user_namespaces() -> bool {
    // Ubuntu allows them in name and then refuses through AppArmor.
    if std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
        .is_ok_and(|on| on.trim() == "1")
    {
        return false;
    }
    if let Ok(clone) = std::fs::read_to_string("/proc/sys/kernel/unprivileged_userns_clone") {
        return clone.trim() == "1";
    }
    if let Ok(max) = std::fs::read_to_string("/proc/sys/user/max_user_namespaces") {
        return max.trim().parse::<u64>().is_ok_and(|n| n > 0);
    }
    cfg!(target_os = "linux")
        && Command::new("unshare")
            .args(["-U", "-r", "true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

#[cfg(unix)]
fn allowed(path: &Path, mode: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid C string; access only reads.
    unsafe { libc::access(path.as_ptr(), mode) == 0 }
}

#[cfg(not(unix))]
fn allowed(_path: &Path, _mode: i32) -> bool {
    true
}

/// What gives the owner of `path` back the use of it.
fn open_up(path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: getuid cannot fail.
        let me = unsafe { libc::getuid() };
        if std::fs::metadata(path).is_ok_and(|m| m.uid() != me) {
            return format!("sudo chown -R \"$(id -un)\" {}", quoted(path));
        }
    }
    format!("chmod -R u+rwX {}", quoted(path))
}

/// The H1 folder and this scope's, readable and writable.
fn folders(report: &mut Report, state: &Path) {
    for (what, dir) in [("H1 folder", scope::home()), ("state folder", state.into())] {
        let there = dir.ancestors().find(|d| d.symlink_metadata().is_ok());
        let there = there.unwrap_or(&dir);
        if !there.is_dir() {
            report.problem(
                format!("{} is not a folder", there.display()),
                format!("mv {0} {0}.aside", quoted(there)),
            );
        } else if !allowed(there, libc::R_OK | libc::W_OK | libc::X_OK) {
            report.problem(
                format!("cannot read and write {}", there.display()),
                open_up(there),
            );
        } else if there == dir {
            report.ok(format!("{what} {} is writable", dir.display()));
        } else {
            report.ok(format!("{what} {} is not made yet", dir.display()));
        }
    }
}

/// The daemon and what it runs, or what a dead one left. The daemon's pid,
/// if one holds the scope.
fn running(report: &mut Report, state: &Path, record: Option<&Record>) -> Option<u32> {
    let pid = std::fs::read_to_string(info_file(state))
        .ok()
        .and_then(|t| serde_json::from_str::<crate::client::Info>(&t).ok())
        .map(|info| info.pid);
    if let Some(client) = Client::find(&report.scope) {
        match pid {
            Some(pid) => report.ok(format!("daemon running (pid {pid})")),
            None => report.ok("daemon running"),
        }
        match client.call("state", json!({})) {
            Ok(state) => live_run(report, &state),
            Err(e) => report.note(format!("its run cannot be read from here: {e}")),
        }
        return pid.or(Some(0));
    }
    if let Some(holder) = daemon::holder(state) {
        let holder = holder.or(pid);
        // A stopped or wedged daemon acts on nothing but SIGKILL.
        let kill = holder.map_or("kill -9 its process".into(), |p| format!("kill -9 {p}"));
        report.problem(
            "a daemon holds this scope but does not answer",
            format!("{kill}, then {}", report.h1("status")),
        );
        return holder.or(Some(0));
    }
    stopped(report, record);
    None
}

/// What a running daemon says of its run.
fn live_run(report: &mut Report, state: &Value) {
    let stuck = &state["stuck"];
    if let Some(file) = stuck["file"].as_str() {
        let why = stuck["why"].as_str().unwrap_or("");
        report.problem(
            format!("the recorded run of {file} cannot resume: {why}"),
            format!(
                "remove the cause (h1 log and h1 restore ID -- FILE bring a file back), then {}",
                report.h1(format!("up {}", quoted(file)))
            ),
        );
        return;
    }
    let run = &state["run"];
    let Some(file) = run["file"].as_str() else {
        report.ok("no plan is up");
        return;
    };
    let units = run["units"].as_array().cloned().unwrap_or_default();
    let count = |state: &str| units.iter().filter(|u| u["state"] == state).count();
    report.ok(format!(
        "plan {file} is up: {} done, {} running, {} waiting, {} failed",
        count("done"),
        count("running"),
        count("waiting") + count("queued"),
        count("failed"),
    ));
    for unit in units.iter().filter(|u| u["state"] == "failed") {
        let name = unit["name"].as_str().unwrap_or("");
        report.problem(
            format!(
                "unit {name} failed: {}",
                unit["note"].as_str().unwrap_or("")
            ),
            format!(
                "{} says why; after putting it right, h1 down and h1 up {} (runs the whole plan again)",
                report.h1(format!("recap {}", quoted(name))),
                quoted(file)
            ),
        );
    }
    let services = run["services"].as_array().cloned().unwrap_or_default();
    for service in services.iter().filter(|s| s["state"] != "healthy") {
        let name = service["name"].as_str().unwrap_or("");
        let said = service["state"].as_str().unwrap_or("");
        let why = service["note"].as_str().unwrap_or("");
        if said == "failed" {
            report.problem(
                format!("service {name} failed: {why}"),
                format!(
                    "{} shows why; then h1 down and h1 up {} (runs the whole plan again)",
                    report.h1(format!("screen {}", quoted(name))),
                    quoted(file)
                ),
            );
        } else {
            report.note(format!("service {name} is {said} {why}"));
        }
    }
}

/// No daemon: what it left running, and the run it would resume.
fn stopped(report: &mut Report, record: Option<&Record>) {
    let Some(record) = record else {
        report.ok("no daemon is running and no run is waiting to resume");
        return;
    };
    let left = daemon::leftovers(record);
    if !left.is_empty() {
        let shown: Vec<String> = left
            .iter()
            .map(|pid| {
                let name = std::fs::read_to_string(format!("/proc/{pid}/comm"));
                format!("{pid} {}", name.unwrap_or_default().trim())
            })
            .collect();
        let fix = match record.plan {
            Some(_) => format!(
                "{} (ends them and resumes the run), or {} (ends them only)",
                report.h1("status"),
                report.h1("down")
            ),
            None => report.h1("down"),
        };
        report.problem(
            format!(
                "processes left by a dead daemon are still running: {}",
                shown.join(", ")
            ),
            fix,
        );
    }
    let done = record.done_units().join(", ");
    let done = if done.is_empty() { "none" } else { &done };
    let Some((file, vars)) = &record.plan else {
        if record.done_units().is_empty() {
            report.ok("no daemon is running and no run is waiting to resume");
        } else {
            report.note(format!(
                "no daemon is running; the next h1 up of the same plan skips the done units: {done}"
            ));
        }
        return;
    };
    let mut up = format!("up {}", quoted(file));
    for (key, value) in vars {
        up.push_str(&format!(" --var {}", quoted(format!("{key}={value}"))));
    }
    match can_resume(report, file, vars, &record.digest) {
        Ok(()) => report.problem(
            format!(
                "no daemon is running, but the run of {} has not ended (done: {done})",
                file.display()
            ),
            format!(
                "{} resumes it without running done units again; {} stops it for good",
                report.h1("status"),
                report.h1("down")
            ),
        ),
        Err(why) => report.problem(
            format!(
                "the run of {} has not ended (done: {done}) and cannot resume by itself: {why}",
                file.display()
            ),
            format!(
                "remove the cause (h1 log and h1 restore ID -- FILE bring a file back), then {}",
                report.h1(up)
            ),
        ),
    }
}

/// Whether a new daemon could build the recorded plan, as it would try to.
fn can_resume(report: &Report, file: &Path, vars: &Vars, digest: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let process: Vars = std::env::vars().collect();
    let (plan, _) = plan::build(plan::Input {
        file,
        text: &text,
        scope: &report.scope,
        process: &process,
        vars,
        probe: false,
    })
    .map_err(|problems| problems.join("; "))?;
    if plan.locked.is_empty() {
        return Ok(());
    }
    if !secrets::Store::at(&scope::home()).kept() {
        return Err("only h1 up can open its secrets: the passphrase is not kept".into());
    }
    if digest != plan.digest {
        return Err("the plan changed since h1 up, so its secrets stay locked".into());
    }
    Ok(())
}

/// The record a next daemon resumes from.
fn state_record(report: &mut Report, state: &Path, record: Option<&Record>, daemon: Option<u32>) {
    let dir = state.join("events");
    let files = outbox::record_files(&dir);
    if files.is_empty() {
        report.ok("no state record yet");
        return;
    }
    let mut fine = true;
    for path in std::iter::once(&dir).chain(&files) {
        if !allowed(path, libc::R_OK | libc::W_OK) {
            report.problem(
                format!("cannot read and write the state record {}", path.display()),
                open_up(&dir),
            );
            fine = false;
            break;
        }
    }
    let damaged = outbox::damaged(&dir);
    if !damaged.is_empty() {
        let names: Vec<String> = damaged.iter().map(|p| p.display().to_string()).collect();
        let kept = match record {
            Some(_) => "the last recorded state still reads",
            None => "no recorded state reads: units done before will run again",
        };
        let next = match (daemon, record) {
            (Some(pid), _) if pid > 0 => format!("kill {pid}, then {}", report.h1("status")),
            (_, Some(r)) if r.plan.is_some() => report.h1("status"),
            _ => report.h1("down"),
        };
        report.problem(
            format!("state record damaged ({kept}): {}", names.join(", ")),
            format!("{next} (sets the damaged file aside; nothing is deleted)"),
        );
    } else if fine {
        report.ok("state record reads");
    }
    let aside = outbox::set_aside_files(&dir);
    if aside > 0 {
        report.note(format!(
            "{aside} damaged record files were set aside in {}",
            dir.display()
        ));
    }
}

fn standing_rules(report: &mut Report) {
    let home = scope::home();
    let file = home.join("rules.json");
    if file.symlink_metadata().is_err() {
        report.ok("no standing rules");
        return;
    }
    let read = rules::list(&home);
    match &read {
        Ok(_) if !allowed(&file, libc::R_OK | libc::W_OK) => {
            report.problem(format!("cannot change {}", file.display()), open_up(&file))
        }
        Ok(rules) => report.ok(format!("standing rules read ({})", rules.len())),
        Err(e) if !allowed(&file, libc::R_OK) => report.problem(e, open_up(&file)),
        Err(e) => {
            let (at, kept) = (quoted(&file), rules::backup(&home));
            let fix = match rules::backup_reads(&home) {
                true => format!("mv {at} {at}.damaged && cp {} {at}", quoted(&kept)),
                false => {
                    format!("mv {at} {at}.damaged, then add the rules again: h1 rule add TEXT")
                }
            };
            report.problem(format!("{e}; no unit counts as done until it reads"), fix);
        }
    }
}

fn disk(report: &mut Report) {
    let need = units::min_free_mb();
    if need == 0 {
        report.note("the disk guard is off (H1_MIN_FREE_MB=0)");
        return;
    }
    let mut least = None;
    let mut low = false;
    let logs = format!(
        "{} (deletes the logs of runs older than 30 days)",
        report.h1("logs prune --older 30d --apply")
    );
    let tree = format!(
        "free space on that disk: du -xh {} | sort -h | tail",
        quoted(&report.scope)
    );
    for (path, fix) in [(report.scope.clone(), tree), (scope::home(), logs)] {
        let Some(free) = units::free_bytes(&path).map(|b| b / (1024 * 1024)) else {
            continue;
        };
        least = Some(least.map_or(free, |l: u64| l.min(free)));
        if free < need {
            low = true;
            report.problem(
                format!(
                    "only {free} MB free on {}: new units wait while it is under {need} MB",
                    path.display()
                ),
                fix,
            );
        }
    }
    if let Some(free) = least.filter(|_| !low) {
        report.ok(format!("disk: {free} MB free"));
    }
}

fn version_store(report: &mut Report) {
    let store = versions::store_of(&report.scope);
    if !store.exists() {
        report.ok("no versions recorded yet");
        return;
    }
    match versions::verify(&store) {
        Ok(()) => report.ok("version store verifies"),
        Err(why) => {
            let at = quoted(&store);
            report.problem(
                format!("version store does not verify: {why}"),
                format!(
                    "mv {at} {at}.damaged (the next run starts a new one; the old one is kept)"
                ),
            );
        }
    }
}
