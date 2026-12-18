//! `h1 reap` and `h1 guard`: the session lifecycle supervisor.
//!
//! The decisions live in `h1-reap` (verdicts, backoff, attempt and window caps). This module only
//! looks at sessions, hands the verdicts to the supervisor, and runs the effects it queues.
//! One plain loop, no recursion: observe, `tick`, execute, sleep. Effects are executed by running
//! h1 itself (`stop`, `renew`, `recover`), so nothing an effect does can call back into the loop.

use std::{
    collections::HashSet,
    env, fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Result, anyhow};
use clap::Args;
use h1_reap::{Budget, Effect, Mode, Observation, Policy, Supervisor, Verdict, classify};
use serde_json::{Value, json};

use crate::{
    battleplan::manifest::{self, RunEvent},
    commands::request_with_timeout,
    hub, session, state, tokens,
};

/// Sessions to look at, and how to report.
#[derive(Debug, Args, Clone)]
pub(crate) struct ScopeArgs {
    /// Only the sessions of this run (the nodes of its manifest).
    #[arg(long, value_name = "RUN", conflicts_with_all = ["names", "all"])]
    run: Option<String>,
    /// Only this session. Repeatable.
    #[arg(long = "name", short = 'n', value_name = "NAME")]
    names: Vec<String>,
    /// Every registered session. Be sure: finished ones are stopped, failed ones re-armed.
    #[arg(long)]
    all: bool,
    /// Say what would be done and do nothing.
    #[arg(long)]
    dry_run: bool,
    /// Append one line per action to this file. Default: `reap.log` / `guard.log` in the session directory.
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(crate) struct ReapArgs {
    #[command(flatten)]
    scope: ScopeArgs,
    /// A finished-looking session must be idle this long before it is stopped (10s, 5m, 1h, or seconds).
    #[arg(long, default_value = "10m", value_name = "TIME", value_parser = parse_duration)]
    ttl: Duration,
}

#[derive(Debug, Args)]
pub(crate) struct GuardArgs {
    #[command(flatten)]
    scope: ScopeArgs,
    /// Look once, act, and exit.
    #[arg(long)]
    once: bool,
    /// Time between looks.
    #[arg(long, default_value = "60s", value_name = "TIME", value_parser = parse_duration)]
    interval: Duration,
    /// A session with open todos and no output for this long counts as stalled.
    #[arg(long, default_value = "30m", value_name = "TIME", value_parser = parse_duration)]
    stall_limit: Duration,
    /// A busy session whose directory saw no file edited for this long counts as spinning. Off by default.
    #[arg(long, value_name = "TIME", value_parser = parse_duration)]
    spin_limit: Option<Duration>,
    /// Renew or recover attempts per session before giving up.
    #[arg(long, default_value_t = 5, value_name = "N")]
    max_attempts: u32,
    /// Stop after this many looks, however many sessions are left.
    #[arg(long, value_name = "N")]
    max_ticks: Option<u64>,
    /// Stop re-arming once the sessions have used N tokens (see `h1 tokens`). With --run, the
    /// run's own `max_tokens` applies when this is left out.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_tokens: Option<u64>,
    /// A session whose log says done and whose screen has no open todo is finished (and left alone) after this much idle time.
    #[arg(long, default_value = "10m", value_name = "TIME", value_parser = parse_duration)]
    ttl: Duration,
    /// Soft context ceiling percentage (e.g. 60) that triggers a daemon-native write-first nudge when 0 edits are detected.
    #[arg(long = "soft-ctx-pct", value_name = "PCT")]
    soft_ctx_pct: Option<f32>,
    /// Hard context ceiling percentage (e.g. 75) that triggers `--on-breach` inside the daemon.
    #[arg(long = "max-ctx-pct", value_name = "PCT")]
    max_ctx_pct: Option<f32>,
    /// Zero-diff duration (e.g. 5m, 30s) before daemon-native write-first nudge.
    #[arg(long = "zero-diff-limit", value_name = "TIME", value_parser = parse_duration)]
    zero_diff_limit: Option<Duration>,
    /// Fallback model(s) for daemon-native failover (repeatable, in priority order).
    #[arg(long = "fallback-model", value_name = "MODEL")]
    fallback_models: Vec<String>,
    /// Action on hard threshold breach inside the daemon: nudge | renew | failover | stop.
    #[arg(long = "on-breach", value_name = "ACTION")]
    on_breach: Option<String>,
}

/// Parses `10s`, `5m`, `2h` or plain seconds.
pub(crate) fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let (digits, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((at, _)) => text.split_at(at),
        None => (text, "s"),
    };
    let count: u64 = digits
        .parse()
        .map_err(|_| format!("{text:?} is not a time: write 10s, 5m, 2h or seconds"))?;
    let seconds = match unit {
        "s" => count,
        "m" => count.saturating_mul(60),
        "h" => count.saturating_mul(3600),
        _ => {
            return Err(format!(
                "{text:?} is not a time: write 10s, 5m, 2h or seconds"
            ));
        }
    };
    Ok(Duration::from_secs(seconds))
}

pub(crate) fn reap(args: ReapArgs) -> Result<i32> {
    // Recover a killed `up` first, as `up`, `down` and `doctor` do: its sessions and claims go.
    check_scope(&args.scope)?;
    if !args.scope.dry_run
        && let Ok(bin) = env::current_exe()
    {
        let runner = crate::battleplan::cli::ProcessRunner { bin };
        for line in crate::battleplan::cli::heal_known_runs(&runner) {
            println!("{line}");
        }
    }
    let policy = Policy {
        ttl: args.ttl,
        ..Policy::default()
    };
    run_loop(
        &args.scope,
        Mode::Reap,
        policy,
        args.scope.dry_run,
        Duration::ZERO,
        Some(1),
        None,
    )
}

/// Reap exactly these sessions with the default finished-idle ttl.
/// Used by `produce` to close finished workers before advancing its queue.
pub(crate) fn reap_names(names: Vec<String>) -> Result<i32> {
    if names.is_empty() {
        return Ok(0);
    }
    reap(ReapArgs {
        scope: ScopeArgs {
            run: None,
            names,
            all: false,
            dry_run: false,
            log: None,
        },
        ttl: Duration::from_secs(600),
    })
}

pub(crate) fn guard(args: GuardArgs) -> Result<i32> {
    // If daemon-native guard parameters are provided, attach the guard directly inside each
    // targeted session/daemon so it evaluates continuously in milliseconds without CLI polling!
    if args.soft_ctx_pct.is_some()
        || args.max_ctx_pct.is_some()
        || args.zero_diff_limit.is_some()
        || !args.fallback_models.is_empty()
        || args.on_breach.is_some()
    {
        check_scope(&args.scope)?;
        let entries = scoped_entries(&args.scope)?;
        if entries.is_empty() {
            println!("no sessions in scope");
            return Ok(0);
        }
        let on_breach = args.on_breach.clone().unwrap_or_else(|| {
            if !args.fallback_models.is_empty() {
                "failover".to_owned()
            } else {
                "renew".to_owned()
            }
        });
        if !matches!(on_breach.as_str(), "nudge" | "renew" | "failover" | "stop") {
            return Err(anyhow!(
                "invalid --on-breach {on_breach:?}; choose from nudge, renew, failover, stop"
            ));
        }
        let config = crate::wire::GuardConfig {
            stall_limit_ms: Some(args.stall_limit.as_millis() as u64),
            spin_limit_ms: args.spin_limit.map(|d| d.as_millis() as u64),
            soft_ctx_pct: args.soft_ctx_pct,
            max_ctx_pct: args.max_ctx_pct,
            zero_diff_limit_ms: args.zero_diff_limit.map(|d| d.as_millis() as u64),
            max_restarts: Some(args.max_attempts),
            fallback_models: args.fallback_models.clone(),
            on_breach,
            nudge_text: None,
        };
        let req = serde_json::to_value(crate::wire::Request::GuardSet { config })?;
        for entry in &entries {
            if args.scope.dry_run {
                println!("would attach daemon guard to {}", entry.name);
            } else {
                request_with_timeout(
                    Path::new(&entry.socket),
                    req.clone(),
                    Duration::from_millis(1500),
                )?;
                println!("attached daemon guard to {}", entry.name);
            }
        }
        return Ok(0);
    }
    let policy = Policy {
        ttl: args.ttl,
        stall_limit: args.stall_limit,
        attempt_cap: args.max_attempts,
        spin_limit: args.spin_limit,
        ..Policy::default()
    };
    let ticks = if args.once || args.scope.dry_run {
        Some(1)
    } else {
        args.max_ticks
    };
    let gate = tokens::gate_for(args.scope.run.as_deref(), args.max_tokens)?;
    run_loop(
        &args.scope,
        Mode::Guard,
        policy,
        args.scope.dry_run,
        args.interval,
        ticks,
        gate.as_ref(),
    )
}

/// The one loop: observe every session in scope, tick the supervisor, execute what it queued.
/// It ends after `max_ticks` looks, or when nothing in scope is left to supervise.
fn run_loop(
    scope: &ScopeArgs,
    mode: Mode,
    policy: Policy,
    dry_run: bool,
    interval: Duration,
    max_ticks: Option<u64>,
    gate: Option<&tokens::Gate>,
) -> Result<i32> {
    check_scope(scope)?;
    let log_path = scope.log.clone().unwrap_or_else(|| {
        let file = if mode == Mode::Reap {
            "reap.log"
        } else {
            "guard.log"
        };
        session::session_dir().join(file)
    });
    let mut supervisor = Supervisor::new(policy);
    let begun = Instant::now();
    let mut ticks = 0u64;
    let mut failures = 0;
    loop {
        let entries = scoped_entries(scope)?;
        if let Some(gate) = gate {
            let spent = tokens::measure(&entries, gate.floor_ms, &gate.claude_dir).spent();
            let budget = Budget {
                max_sessions: None,
                max_tokens: Some(gate.limit),
            };
            if let Err(over) = budget.check_spawn(0, spent) {
                stop_for_budget(&over.to_string(), scope, &log_path, dry_run);
                return Ok(1);
            }
        }
        let seen: Vec<(String, Verdict)> = entries
            .iter()
            .map(|entry| {
                let look = look_at(entry, &policy);
                let verdict = classify(&look.observation(), &policy);
                (entry.name.clone(), verdict)
            })
            .collect();
        if ticks == 0 && seen.is_empty() {
            println!("no sessions in scope");
        }
        for effect in supervisor.tick(begun.elapsed(), mode, &seen) {
            if !dry_run && matches!(effect, Effect::Stop { .. } | Effect::GiveUp { .. }) {
                for line in unmount_session(effect.name(), scope.run.as_deref()) {
                    note(&line, &log_path);
                }
            }
            let outcome = if dry_run { Ok(()) } else { execute(&effect) };
            if outcome.is_ok() && !dry_run && matches!(effect, Effect::Stop { .. }) {
                for line in release_session(effect.name(), scope.run.as_deref()) {
                    note(&line, &log_path);
                }
            }
            if outcome.is_err() {
                failures += 1;
            }
            report(&effect, &outcome, dry_run, scope, &log_path);
        }
        ticks += 1;
        let done = seen.is_empty() || supervisor.settled();
        if max_ticks.is_some_and(|cap| ticks >= cap) || (done && mode == Mode::Guard) {
            break;
        }
        thread::sleep(interval);
    }
    Ok(i32::from(failures > 0))
}

/// The guard's token limit is reached: say so once, log it, and leave. Sessions that are running
/// are not touched; the guard just stops bringing failed ones back.
fn stop_for_budget(over: &str, scope: &ScopeArgs, log: &Path, dry_run: bool) {
    let line = format!("budget: {over}; not re-arming anything, running sessions are left alone");
    println!("{line}");
    if dry_run {
        return;
    }
    if let Some(parent) = log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{} {line}", hub::now_ms());
    }
    if let Some(run) = &scope.run {
        let _ = manifest::append_event(
            run,
            RunEvent {
                at_ms: hub::now_ms(),
                node: String::new(),
                kind: "budget".to_owned(),
                detail: over.to_owned(),
            },
        );
    }
}

fn check_scope(scope: &ScopeArgs) -> Result<()> {
    if scope.run.is_none() && scope.names.is_empty() && !scope.all {
        return Err(anyhow!(
            "say which sessions: --run RUN, -n NAME (repeatable) or --all"
        ));
    }
    Ok(())
}

/// The registry entries the scope names, looked up again on every pass.
fn scoped_entries(scope: &ScopeArgs) -> Result<Vec<session::Entry>> {
    entries_in_scope(scope.run.as_deref(), &scope.names, scope.all)
}

/// The same lookup for a command that takes `--run`, `-n` and `--all` without the rest of `ScopeArgs`.
pub(crate) fn entries_in_scope(
    run: Option<&str>,
    names: &[String],
    all: bool,
) -> Result<Vec<session::Entry>> {
    let entries = session::entries();
    if all {
        return Ok(entries);
    }
    let wanted: HashSet<String> = match run {
        Some(run) => manifest::Manifest::read(&manifest::path_for(run))
            .map_err(|_| anyhow!("no run named {run:?} (see `h1 runs`)"))?
            .nodes
            .into_iter()
            .map(|node| node.name)
            .collect(),
        None => names.iter().cloned().collect(),
    };
    Ok(entries
        .into_iter()
        .filter(|entry| wanted.contains(&entry.name))
        .collect())
}

/// What one look at a session found. Owned, so the borrowed `Observation` is built on demand.
struct Look {
    screen: String,
    log_tail: String,
    idle: Duration,
    host_alive: bool,
    process_alive: bool,
    since_edit: Option<Duration>,
}

impl Look {
    fn observation(&self) -> Observation<'_> {
        Observation {
            log_tail: &self.log_tail,
            screen: &self.screen,
            idle: self.idle,
            record_present: true,
            host_alive: self.host_alive,
            process_alive: self.process_alive,
            since_edit: self.since_edit,
        }
    }
}

const ASK: Duration = Duration::from_millis(1500);
const LOG_TAIL_BYTES: u64 = 4096;
/// Most directory entries visited when looking for the newest edit.
const EDIT_SCAN_CAP: usize = 20_000;

fn look_at(entry: &session::Entry, policy: &Policy) -> Look {
    let socket = PathBuf::from(&entry.socket);
    let screen = request_with_timeout(&socket, json!({ "op": "screen" }), ASK)
        .ok()
        .and_then(|answer| {
            answer
                .get("screen")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let host_alive = screen.is_some();
    let screen = screen.unwrap_or_default();
    let status = host_alive
        .then(|| request_with_timeout(&socket, json!({ "op": "status" }), ASK).ok())
        .flatten();
    let field = |key: &str| {
        status
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(Value::as_u64)
    };
    let process_alive = status
        .as_ref()
        .is_none_or(|s| s.get("running").and_then(Value::as_bool) != Some(false));
    let idle = Duration::from_millis(field("quiet_ms").unwrap_or(0));
    let uptime = field("uptime_ms").map(Duration::from_millis);
    // A session's own log says it is done; without one, the last lines of its screen do.
    let log_tail = entry
        .resume_log
        .as_deref()
        .and_then(|path| read_tail(Path::new(path)))
        .unwrap_or_else(|| state::tail_lines(&screen, 20));
    let since_edit = match (policy.spin_limit, entry.cwd.as_deref()) {
        (Some(_), Some(cwd)) => newest_edit(Path::new(cwd), EDIT_SCAN_CAP)
            .map(|at| SystemTime::now().duration_since(at).unwrap_or_default())
            .map(|ago| uptime.map_or(ago, |up| ago.min(up))),
        _ => None,
    };
    Look {
        screen,
        log_tail,
        idle,
        host_alive,
        process_alive,
        since_edit,
    }
}

/// The last few KiB of a file as text, or None when it cannot be read.
fn read_tail(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(LOG_TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Modification time of the newest file under `root`, visiting at most `cap` entries. Walks with
/// an explicit stack, never follows links, and skips directories that change without anyone editing.
pub(crate) fn newest_edit(root: &Path, cap: usize) -> Option<SystemTime> {
    const SKIP: [&str; 5] = [".git", "target", "node_modules", ".venv", "__pycache__"];
    let mut newest: Option<SystemTime> = None;
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(directory) = stack.pop() {
        let Ok(items) = fs::read_dir(&directory) else {
            continue;
        };
        for item in items.flatten() {
            visited += 1;
            if visited > cap {
                return newest;
            }
            let Ok(kind) = item.file_type() else { continue };
            if kind.is_dir() {
                let name = item.file_name();
                if !SKIP.iter().any(|skip| name == *skip) {
                    stack.push(item.path());
                }
            } else if kind.is_file()
                && let Ok(modified) = item.metadata().and_then(|meta| meta.modified())
            {
                newest = Some(newest.map_or(modified, |at| at.max(modified)));
            }
        }
    }
    newest
}

/// A session `reap` stops as finished, or that `guard` gives up on, gets its run's `unmount`
/// calls first (spec 008). They are taken out of the run's snapshot, so `down` does not repeat
/// them; a failing call is reported and never holds up the stop. Nothing is released here: the
/// run's claims stay for `down`.
fn unmount_session(name: &str, run: Option<&str>) -> Vec<String> {
    with_run(name, run, |runner, run_dir| {
        crate::battleplan::hooks::run_unmount_for(runner, run_dir, name)
    })
}

/// After `reap` stopped a session: the unmount `release` steps it declared free what its setup
/// claimed. Guard giving up stops nothing, so it releases nothing.
fn release_session(name: &str, run: Option<&str>) -> Vec<String> {
    with_run(name, run, |runner, run_dir| {
        crate::battleplan::hooks::release_for(runner, run_dir, name)
    })
}

fn with_run(
    name: &str,
    run: Option<&str>,
    act: impl Fn(&crate::battleplan::cli::ProcessRunner, &Path) -> Vec<String>,
) -> Vec<String> {
    let Some(run) = run
        .map(str::to_owned)
        .or_else(|| manifest::run_of_node(name))
    else {
        return Vec::new();
    };
    let Ok(bin) = env::current_exe() else {
        return Vec::new();
    };
    let runner = crate::battleplan::cli::ProcessRunner { bin };
    act(
        &runner,
        &crate::battleplan::cli::h1_home().join("runs").join(run),
    )
}

/// One line on stdout and in the log.
fn note(line: &str, log: &Path) {
    println!("{line}");
    if let Some(parent) = log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{} {line}", hub::now_ms());
    }
}

/// Runs one effect by running h1 itself, so a failure carries the command's own reason.
fn execute(effect: &Effect) -> Result<(), String> {
    let args: Vec<&str> = match effect {
        Effect::Stop { name } => vec!["stop", "-n", name],
        Effect::Renew { name, .. } => vec!["renew", "-n", name],
        Effect::Recover { name, .. } => vec!["recover", "-n", name],
        Effect::GiveUp { .. } | Effect::Suspend { .. } => return Ok(()),
    };
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let output = Command::new(exe)
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let text = [&output.stderr, &output.stdout]
        .iter()
        .map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned())
        .find(|text| !text.is_empty())
        .unwrap_or_else(|| format!("h1 {} failed", args[0]));
    Err(text.lines().next().unwrap_or_default().to_owned())
}

/// One line on stdout, one in the log, and (when something really happened) one event in the run's record.
fn report(
    effect: &Effect,
    outcome: &Result<(), String>,
    dry_run: bool,
    scope: &ScopeArgs,
    log: &Path,
) {
    let result = match outcome {
        Ok(()) => String::new(),
        Err(reason) => format!(" -> failed: {reason}"),
    };
    let line = if dry_run {
        format!(
            "would {} {}: {}",
            effect.verb(),
            effect.name(),
            effect.detail()
        )
    } else {
        format!(
            "{} {}: {}{result}",
            effect.kind(),
            effect.name(),
            effect.detail()
        )
    };
    println!("{line}");
    if dry_run {
        return;
    }
    if let Some(parent) = log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{} {line}", hub::now_ms());
    }
    let run = scope
        .run
        .clone()
        .or_else(|| manifest::run_of_node(effect.name()));
    if let Some(run) = run {
        let _ = manifest::append_event(
            &run,
            RunEvent {
                at_ms: hub::now_ms(),
                node: effect.name().to_owned(),
                kind: effect.kind().to_owned(),
                detail: format!("{}{result}", effect.detail()),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_with_units_and_reject_junk() {
        let secs = Duration::from_secs;
        for (text, want) in [
            ("10s", Some(secs(10))),
            ("5m", Some(secs(300))),
            ("2h", Some(secs(7200))),
            ("90", Some(secs(90))),
            (" 7s ", Some(secs(7))),
            ("", None),
            ("m", None),
            ("5x", None),
            ("-5s", None),
            ("1.5m", None),
        ] {
            assert_eq!(parse_duration(text).ok(), want, "{text:?}");
        }
    }

    #[test]
    fn newest_edit_sees_files_skips_noise_dirs_and_honors_the_cap() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(newest_edit(root.path(), 100), None);
        fs::create_dir_all(root.path().join("src/deep")).unwrap();
        fs::create_dir_all(root.path().join("target")).unwrap();
        fs::write(root.path().join("src/deep/a.rs"), "a").unwrap();
        let old = newest_edit(root.path(), 100).unwrap();
        // a file under a skipped directory never counts, however new.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(root.path().join("target/out.o"), "x").unwrap();
        assert_eq!(newest_edit(root.path(), 100), Some(old));
        // a cap of one entry cannot reach the nested file.
        assert_eq!(newest_edit(root.path(), 1), None);
    }

    #[test]
    fn scope_is_required_and_the_tail_of_a_log_is_bounded() {
        let none = ScopeArgs {
            run: None,
            names: vec![],
            all: false,
            dry_run: false,
            log: None,
        };
        assert!(check_scope(&none).is_err());
        let named = ScopeArgs {
            names: vec!["w".into()],
            ..none
        };
        assert!(check_scope(&named).is_ok());
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("r.log");
        fs::write(&log, format!("{}LAB-DONE", "x".repeat(10_000))).unwrap();
        let tail = read_tail(&log).unwrap();
        assert_eq!(tail.len() as u64, LOG_TAIL_BYTES);
        assert!(tail.ends_with("LAB-DONE"));
        assert_eq!(read_tail(&dir.path().join("missing")), None);
    }
}
