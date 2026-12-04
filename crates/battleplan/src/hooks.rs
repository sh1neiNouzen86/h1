//! Lifecycle hook execution for `up` and `down` (spec 008 phase 2).
//!
//! Every step becomes one `h1` command run through the [`LabRunner`](crate::cli::LabRunner), or a
//! host command for `run`. The order and the failure rules are fixed:
//!
//! - `setup` runs before a node is opened, in plan order (parents first). `alloc "port"` claims a
//!   port for the run; `alloc "worktree"`, `alloc "clone"` and `alloc "tmp"` create a directory that
//!   must not exist yet; each exports its value to the session's environment under `env`.
//!   `alloc "proc"` starts a host process that lives until the run is released; `run` runs a host
//!   command to completion.
//! - `mount` runs right after the node's host answers.
//! - A failing `setup`, `open` or `mount` step rolls the whole run back: opened sessions stop in
//!   reverse order and everything the run claimed is released.
//! - `unmount` runs on `down`, before the sessions stop, and for one session when `reap` stops it
//!   as finished or `guard` gives up on it; each call runs at most once. A step that fails or times
//!   out is reported and skipped; it never blocks the stop and the release that follow.
//!
//! Every hook is checked before anything happens, so an unsupported step fails the run with
//! nothing opened or claimed. Secrets (`${vault.*}`) reach only a `run` step's environment. The
//! unmount snapshot kept for `down` holds literal text only, never an environment value or a secret.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::spec::{HookValue, LifecycleHook, LifecycleStep, RenderCtx, Templ};

/// Seconds an unmount `send` waits for the session to go quiet when the step names no `timeout`.
const DEFAULT_TIMEOUT_S: u64 = 30;

/// Hooks per harness label, as loaded (stamped per replica).
pub type HookMap = HashMap<String, Vec<LifecycleHook>>;

/// One `h1` call kept for `down`. Literal text only, or values h1 itself chose (a port number, a
/// path it created).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmountCall {
    pub args: Vec<String>,
    /// The session the call belongs to. Older snapshots lack it; their calls name it with `-n`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
}

/// Resource kinds a setup `alloc` can claim and a `release` step can free.
const KINDS: [&str; 5] = ["port", "worktree", "tmp", "clone", "proc"];

/// One claim a session's setup made: what `release` steps act on.
#[derive(Debug, Clone)]
pub struct Claim {
    pub kind: String,
    pub value: String,
    journal_id: String,
}

fn attr<'a>(step: &'a LifecycleStep, key: &str) -> Option<&'a HookValue> {
    step.attributes
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

fn text_attr<'a>(step: &'a LifecycleStep, key: &str) -> Result<Option<&'a Templ>, String> {
    match attr(step, key) {
        None => Ok(None),
        Some(HookValue::Text(t)) => Ok(Some(t)),
        Some(_) => Err(format!("{} step: {key} must be a string", step.kind)),
    }
}

fn bool_attr(step: &LifecycleStep, key: &str) -> Result<bool, String> {
    match attr(step, key) {
        None => Ok(false),
        Some(HookValue::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{} step: {key} must be true or false", step.kind)),
    }
}

/// `"60s"`, `"2m"` or a bare number of seconds.
fn timeout_attr(step: &LifecycleStep) -> Result<u64, String> {
    let text = match attr(step, "timeout") {
        None => return Ok(DEFAULT_TIMEOUT_S),
        Some(HookValue::Number(n)) => n.clone(),
        Some(HookValue::Text(t)) if is_literal(t) => t.display(),
        Some(_) => return Err(format!("{} step: timeout must be like \"60s\"", step.kind)),
    };
    let (digits, scale) = match text.strip_suffix('s') {
        Some(d) => (d, 1),
        None => match text.strip_suffix('m') {
            Some(d) => (d, 60),
            None => (text.as_str(), 1),
        },
    };
    digits
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= 3600)
        .map(|n| n * scale)
        .ok_or_else(|| format!("{} step: timeout {text:?} must be 1s to 60m", step.kind))
}

fn is_literal(t: &Templ) -> bool {
    t.0.iter().all(|p| matches!(p, crate::spec::Part::Lit(_)))
}

fn wait_quiet(step: &LifecycleStep) -> Result<bool, String> {
    match text_attr(step, "wait")? {
        None => Ok(false),
        Some(t) if t.display() == "quiet" => Ok(true),
        Some(t) => Err(format!(
            "send step: wait {:?} is not supported; use \"quiet\"",
            t.display()
        )),
    }
}

/// Reject, before anything runs, every step this release cannot execute.
pub fn validate(hooks: &HookMap) -> Result<(), String> {
    for (harness, list) in hooks {
        let setup_kinds: Vec<&str> = list
            .iter()
            .filter(|h| h.name == "setup")
            .flat_map(|h| &h.steps)
            .filter(|s| s.kind == "alloc")
            .filter_map(|s| s.label.as_deref())
            .collect();
        for hook in list {
            let mut claimed_so_far: Vec<&str> = Vec::new();
            for step in &hook.steps {
                if step.kind == "release" {
                    let kind = step.label.as_deref().unwrap_or_default();
                    let earlier = match hook.name.as_str() {
                        "setup" => claimed_so_far.contains(&kind),
                        _ => setup_kinds.contains(&kind),
                    };
                    if !step.attributes.is_empty() {
                        return Err(format!(
                            "harness {harness}: {} step release \"{kind}\" (line {}) takes no \
                             attributes: it frees everything of that kind this session's setup \
                             claimed",
                            hook.name, step.line
                        ));
                    }
                    if !KINDS.contains(&kind) || !earlier {
                        return Err(format!(
                            "harness {harness}: {} step release \"{kind}\" (line {}) must name a \
                             kind this harness's setup allocates{}",
                            hook.name,
                            step.line,
                            if hook.name == "setup" {
                                " before it"
                            } else {
                                ""
                            }
                        ));
                    }
                }
                if step.kind == "alloc"
                    && let Some(kind) = step.label.as_deref()
                {
                    claimed_so_far.push(kind);
                }
                let ok = match (hook.name.as_str(), step.kind.as_str()) {
                    ("setup", "alloc") => matches!(
                        step.label.as_deref(),
                        Some("port" | "worktree" | "tmp" | "clone" | "proc")
                    ),
                    ("setup", "run" | "release") => true,
                    ("mount", "send" | "signal" | "relation") => true,
                    ("unmount", "send" | "signal" | "release") => true,
                    _ => false,
                };
                if !ok {
                    let what = match &step.label {
                        Some(l) => format!("{} \"{l}\"", step.kind),
                        None => step.kind.clone(),
                    };
                    return Err(format!(
                        "harness {harness}: {} step {what} (line {}) is not executed by this h1; \
                         supported: setup alloc \"port\"/\"worktree\"/\"tmp\"/\"clone\"/\"proc\" , run and release, mount \
                         send/signal/relation, unmount send/signal/release",
                        hook.name, step.line
                    ));
                }
                if step.kind == "send" {
                    wait_quiet(step)?;
                    timeout_attr(step)?;
                }
                let needs: &[&str] = match (step.kind.as_str(), step.label.as_deref()) {
                    ("alloc", Some("worktree" | "tmp")) => &["path"],
                    ("alloc", Some("clone")) => &["source", "path"],
                    ("alloc", Some("proc")) | ("run", _) => &["command"],
                    _ => &[],
                };
                if let Some(missing) = needs.iter().find(|k| attr(step, k).is_none()) {
                    return Err(format!(
                        "harness {harness}: {} step (line {}) needs {missing}",
                        hook.name, step.line
                    ));
                }
                if hook.name == "unmount" {
                    for (key, value) in &step.attributes {
                        if let HookValue::Text(t) = value
                            && !is_literal(t)
                        {
                            return Err(format!(
                                "harness {harness}: unmount {} step: {key} must be literal text \
                                 (it is kept until down, where no environment or vault is read)",
                                step.kind
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Everything a step needs while it runs.
pub struct Ctx<'a> {
    pub runner: &'a dyn crate::cli::LabRunner,
    pub run: &'a str,
    /// Session name of the node the hook belongs to.
    pub session: &'a str,
    /// Harness label -> session name, for `relation` targets.
    pub sessions: &'a HashMap<String, String>,
    pub render: &'a RenderCtx<'a>,
    /// Where `run` commands start: the directory of the `.bp` file.
    pub cwd: &'a Path,
    /// Secret values seen so far, for scrubbing error text.
    pub secrets: &'a mut Vec<String>,
    /// The run directory: its `journal.jsonl` records every claim before it is made.
    pub journal: &'a Path,
    /// What this session's setup has claimed so far, for `release` steps.
    pub claims: Vec<Claim>,
}

/// Journal a claim before its side effect: `pending`, then `allocating`. Returns the record id.
fn intend(ctx: &Ctx, kind: &str, value: &str) -> Result<String, String> {
    let record = crate::journal::begin(ctx.journal, ctx.run, kind, value)
        .map_err(|e| format!("journal {}: {e}", ctx.journal.display()))?;
    crate::journal::mark(ctx.journal, &record.id, crate::journal::State::Allocating)
        .map_err(|e| format!("journal {}: {e}", ctx.journal.display()))?;
    Ok(record.id)
}

/// The claim is made and recorded in h1's registry.
fn prepared(ctx: &Ctx, id: &str) -> Result<(), String> {
    crate::journal::mark(ctx.journal, id, crate::journal::State::Prepared)
        .map(|_| ())
        .map_err(|e| format!("journal {}: {e}", ctx.journal.display()))
}

fn render(ctx: &Ctx, t: &Templ) -> Result<String, String> {
    t.render(ctx.render)
}

fn h1(ctx: &Ctx, args: &[String]) -> Result<String, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    ctx.runner.h1(&refs)
}

/// Run one `setup` hook. Returns env pairs to add to the session (`HTTP_PORT=46001`).
pub fn setup(ctx: &mut Ctx, hook: &LifecycleHook) -> Result<Vec<(String, String)>, String> {
    let mut env = Vec::new();
    for step in &hook.steps {
        match step.kind.as_str() {
            "alloc" => {
                let kind = step.label.clone().unwrap_or_else(|| "port".to_owned());
                let (value, journal_id) = match kind.as_str() {
                    "proc" => alloc_proc(ctx, step)?,
                    "worktree" | "tmp" | "clone" => alloc_path(ctx, step)?,
                    _ => alloc_port(ctx, step)?,
                };
                ctx.claims.push(Claim {
                    kind: kind.clone(),
                    value: value.clone(),
                    journal_id,
                });
                if kind != "proc"
                    && let Some(name) = text_attr(step, "env")?
                {
                    env.push((render(ctx, name)?, value));
                }
            }
            "run" => run_command(ctx, step)?,
            "release" => release_claims(ctx, step.label.as_deref().unwrap_or_default())?,
            other => return Err(format!("setup step {other} is not executed")),
        }
    }
    Ok(env)
}

fn alloc_port(ctx: &Ctx, step: &LifecycleStep) -> Result<(String, String), String> {
    let range = text_attr(step, "range")?
        .map(|t| render(ctx, t))
        .transpose()?
        .unwrap_or_else(|| "40000-49999".to_owned());
    let id = intend(ctx, "port", &range)?;
    let out = h1(
        ctx,
        &[
            "ports".into(),
            "alloc".into(),
            "--run".into(),
            ctx.run.to_owned(),
            "--range".into(),
            range,
        ],
    )?;
    prepared(ctx, &id)?;
    Ok((out.trim().to_owned(), id))
}

/// `alloc "worktree" { path ref }`, `alloc "clone" { source path ref }` or `alloc "tmp" { path }`.
/// The path must not exist: h1 only
/// claims what it creates, so a release can never remove someone else's directory. The claim is
/// recorded after the directory exists; a crash in between leaves an unrecorded directory behind,
/// never a recorded one that is not h1's.
fn alloc_path(ctx: &Ctx, step: &LifecycleStep) -> Result<(String, String), String> {
    let kind = step.label.as_deref().unwrap_or("tmp");
    let path = text_attr(step, "path")?.ok_or_else(|| format!("alloc \"{kind}\" needs path"))?;
    let path = ctx.cwd.join(render(ctx, path)?);
    if path.exists() {
        return Err(format!(
            "alloc \"{kind}\": {} already exists; h1 only claims a path it creates",
            path.display()
        ));
    }
    let id = intend(ctx, kind, &path.display().to_string())?;
    if kind == "clone" {
        let source = text_attr(step, "source")?.ok_or("alloc \"clone\" needs source")?;
        let source = render(ctx, source)?;
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(ctx.cwd).args(["clone", "--quiet"]);
        if let Some(r) = text_attr(step, "ref")? {
            cmd.arg("--branch").arg(render(ctx, r)?);
        }
        let out = cmd
            .arg("--")
            .arg(&source)
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("git clone: {e}"))?;
        if !out.status.success() {
            // git removes what it made of the target when a clone fails.
            return Err(format!(
                "git clone {source} {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    } else if kind == "worktree" {
        let mut cmd = std::process::Command::new("git");
        // A named branch, not a detached HEAD: commits made in the worktree stay reachable after
        // `down` removes it.
        let branch = format!("h1/{}/{}", ctx.run, ctx.session);
        cmd.arg("-C")
            .arg(ctx.cwd)
            .args(["worktree", "add", "-b", &branch])
            .arg(&path);
        if let Some(r) = text_attr(step, "ref")? {
            cmd.arg(render(ctx, r)?);
        }
        let out = cmd
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("git worktree add: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git worktree add {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    } else {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        // create_dir, not create_dir_all: it fails if the path appeared meanwhile.
        std::fs::create_dir(&path).map_err(|e| format!("create {}: {e}", path.display()))?;
    }
    let value = path.display().to_string();
    h1(
        ctx,
        &[
            "alloc".into(),
            "--run".into(),
            ctx.run.to_owned(),
            kind.to_owned(),
            value.clone(),
        ],
    )?;
    prepared(ctx, &id)?;
    Ok((value, id))
}

/// `alloc "proc" { command env }`: start a host process that lives as long as the run. It is
/// journalled before it starts, its id is journalled right after, and then it is recorded for the
/// run, so `down`, a failed `up` and the recovery of a killed `up` all stop it. It gets its own
/// process group, so a Ctrl-C meant for `up` does not reach it; stdin, stdout and stderr are null.
fn alloc_proc(ctx: &mut Ctx, step: &LifecycleStep) -> Result<(String, String), String> {
    let (argv, env) = host_command(ctx, step)?;
    let id = intend(ctx, "proc", "")?;
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .envs(env)
        .current_dir(ctx.cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let _ = crate::journal::release(ctx.journal, &id);
            return Err(format!("alloc \"proc\" {}: {e}", argv[0]));
        }
    };
    let token = proc_token(child.id());
    // Not waited on: it outlives `up`, and `down` or a rollback stops it through the registry.
    drop(child);
    crate::journal::set_value(ctx.journal, &id, &token).map_err(|e| journal_err(ctx, e))?;
    h1(
        ctx,
        &[
            "alloc".into(),
            "--run".into(),
            ctx.run.to_owned(),
            "proc".into(),
            token.clone(),
        ],
    )?;
    prepared(ctx, &id)?;
    Ok((token, id))
}

fn release_args(run: &str, claim: &Claim) -> Vec<String> {
    vec![
        "release".into(),
        "--run".into(),
        run.to_owned(),
        "--kind".into(),
        claim.kind.clone(),
        "--value".into(),
        claim.value.clone(),
    ]
}

/// A setup `release "KIND"`: free what this session's setup claimed of that kind so far, now.
fn release_claims(ctx: &mut Ctx, kind: &str) -> Result<(), String> {
    let (mine, rest): (Vec<Claim>, Vec<Claim>) = std::mem::take(&mut ctx.claims)
        .into_iter()
        .partition(|c| c.kind == kind);
    ctx.claims = rest;
    for claim in mine {
        let out = h1(ctx, &release_args(ctx.run, &claim))?;
        if let Some(kept) = out.lines().find(|l| l.starts_with("kept ")) {
            return Err(format!("release \"{kind}\": h1 {kept}"));
        }
        crate::journal::release(ctx.journal, &claim.journal_id).map_err(|e| journal_err(ctx, e))?;
    }
    Ok(())
}

/// The calls an unmount `release` step makes for this session, known once its setup has run.
pub fn unmount_release_calls(ctx: &Ctx, hook: &LifecycleHook) -> Vec<UnmountCall> {
    hook.steps
        .iter()
        .filter(|s| s.kind == "release")
        .flat_map(|s| {
            ctx.claims
                .iter()
                .filter(move |c| Some(c.kind.as_str()) == s.label.as_deref())
        })
        .map(|claim| UnmountCall {
            args: release_args(ctx.run, claim),
            session: ctx.session.to_owned(),
        })
        .collect()
}

/// Add calls to the run's unmount snapshot.
pub fn append_unmount(run_dir: &Path, calls: Vec<UnmountCall>) -> Result<(), String> {
    if calls.is_empty() {
        return Ok(());
    }
    let path = unmount_path(run_dir);
    let mut all: Vec<UnmountCall> = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?,
        Err(_) => Vec::new(),
    };
    all.extend(calls);
    write_atomic(&path, &all)
}

/// Close the journal of a run whose claims h1 has released: every open record ends `released`.
pub fn close_journal(run_dir: &Path, run: &str) -> Result<(), String> {
    for record in crate::journal::reconcile_run(run_dir, run) {
        crate::journal::release(run_dir, &record.id)
            .map_err(|e| format!("journal {}: {e}", run_dir.display()))?;
    }
    Ok(())
}

/// Move every open record of a run to `state`: `running` once `up` is done, `stopping` before
/// `down` releases, `rolling_back` before a failed or interrupted `up` releases.
pub fn mark_all(run_dir: &Path, run: &str, state: crate::journal::State) {
    for record in crate::journal::reconcile_run(run_dir, run) {
        let _ = crate::journal::mark(run_dir, &record.id, state);
    }
}

/// After a crash, a directory journalled `allocating` may exist without being in h1's registry
/// (created, then killed before `h1 alloc`). h1 checked it did not exist before creating it, so it
/// is h1's: remove it the safe way (a worktree only through git, never forced). A `proc` still
/// `allocating` is a host command `up` was waiting on when it died: stop it. Run this before
/// `rolling_back`, which ends the `allocating` state. Returns one line per directory or process.
pub fn sweep_unrecorded(run_dir: &Path, run: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for record in crate::journal::reconcile_run(run_dir, run) {
        if record.state != crate::journal::State::Allocating {
            continue;
        }
        if record.kind == "proc" {
            lines.push(if stop_proc(&record.value) {
                format!("stopped unrecorded proc {}", record.value)
            } else {
                "kept unrecorded proc (it was started but its id never reached the journal)"
                    .to_owned()
            });
            continue;
        }
        let path = Path::new(&record.value);
        if !path.exists() {
            continue;
        }
        let removed = match record.kind.as_str() {
            "worktree" => std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(["worktree", "remove"])
                .arg(path)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false),
            // Never recorded, so no session ever worked in it.
            "tmp" | "clone" => std::fs::remove_dir_all(path).is_ok(),
            _ => false,
        };
        lines.push(if removed {
            format!("removed unrecorded {} {}", record.kind, path.display())
        } else {
            format!(
                "kept unrecorded {} {} (could not remove it safely)",
                record.kind,
                path.display()
            )
        });
    }
    lines
}

type EnvPairs = Vec<(String, String)>;

/// The command and environment of a `run` step or an `alloc "proc"` step. Values rendered from a
/// template or a vault are remembered as secrets, for scrubbing error text.
fn host_command(ctx: &mut Ctx, step: &LifecycleStep) -> Result<(Vec<String>, EnvPairs), String> {
    let what = match step.label.as_deref() {
        Some(l) => format!("{} \"{l}\"", step.kind),
        None => step.kind.clone(),
    };
    let argv: Vec<String> = match attr(step, "command") {
        Some(HookValue::List(items)) if !items.is_empty() => items
            .iter()
            .map(|v| match v {
                HookValue::Text(t) => render(ctx, t),
                _ => Err(format!("{what} step: command must be a list of strings")),
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(format!("{what} step: command must be a non-empty list")),
    };
    let mut env: Vec<(String, String)> = Vec::new();
    match attr(step, "env") {
        None => {}
        Some(HookValue::Map(pairs)) => {
            for (key, value) in pairs {
                let HookValue::Text(t) = value else {
                    return Err(format!("{what} step: env {key} must be a string"));
                };
                let rendered = render(ctx, t)?;
                if t.has_vault() || !is_literal(t) {
                    ctx.secrets.push(rendered.clone());
                }
                env.push((key.clone(), rendered));
            }
        }
        Some(_) => return Err(format!("{what} step: env must be a map")),
    }
    Ok((argv, env))
}

/// A process as the journal records it: `PID`, plus `@START` (clock ticks since boot) where the
/// OS tells it, so a later kill never hits an unrelated process that reused the id.
fn proc_token(pid: u32) -> String {
    match proc_start(pid) {
        Some(start) => format!("{pid}@{start}"),
        None => pid.to_string(),
    }
}

#[cfg(target_os = "linux")]
fn proc_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the command name, which is in parentheses and may hold spaces: state is
    // field 3 overall and starttime is field 22.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn proc_start(_pid: u32) -> Option<u64> {
    None
}

/// Stop the process a token names, if it is still that process. Returns false when the token is
/// empty or unreadable (the spawn never got recorded), true when it is gone afterwards.
pub fn stop_proc(token: &str) -> bool {
    let (pid, start) = match token.split_once('@') {
        Some((pid, start)) => (pid, start.parse::<u64>().ok()),
        None => (token, None),
    };
    let Ok(pid) = pid.parse::<u32>() else {
        return false;
    };
    if start.is_some() && proc_start(pid) != start {
        return true; // that process has exited; the id may belong to another one now
    }
    #[cfg(unix)]
    let _ = std::process::Command::new("kill")
        .arg(pid.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    #[cfg(windows)]
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    true
}

fn journal_err(ctx: &Ctx, e: std::io::Error) -> String {
    format!("journal {}: {e}", ctx.journal.display())
}

/// Run a host command to completion. It is journalled as a `proc` before it starts and its id
/// is filled in right after, so a kill of `up` while it runs leaves a record the next `up` or
/// `down` uses to stop it.
fn run_command(ctx: &mut Ctx, step: &LifecycleStep) -> Result<(), String> {
    let (argv, env) = host_command(ctx, step)?;
    let id = intend(ctx, "proc", "")?;
    let spawned = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .envs(env)
        .current_dir(ctx.cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            let _ = crate::journal::release(ctx.journal, &id);
            return Err(format!("run {}: {e}", argv[0]));
        }
    };
    if let Err(e) = crate::journal::set_value(ctx.journal, &id, &proc_token(child.id())) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(journal_err(ctx, e));
    }
    let status = child.wait().map_err(|e| format!("run {}: {e}", argv[0]));
    crate::journal::release(ctx.journal, &id).map_err(|e| journal_err(ctx, e))?;
    let status = status?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("run {} failed ({status})", argv[0]))
    }
}

/// `h1` argv for a `send` or `signal` step, plus the wait that follows a quiet send.
fn session_calls(
    ctx: &Ctx,
    step: &LifecycleStep,
    text: &dyn Fn(&Templ) -> Result<String, String>,
) -> Result<Vec<Vec<String>>, String> {
    let session = ctx.session.to_owned();
    match step.kind.as_str() {
        "send" => {
            let body = text_attr(step, "text")?
                .ok_or("send step needs text")?
                .clone();
            let mut calls = vec![vec![
                "send".into(),
                "-n".into(),
                session.clone(),
                text(&body)?,
                "-e".into(),
            ]];
            if wait_quiet(step)? {
                calls.push(vec![
                    "wait".into(),
                    "-n".into(),
                    session,
                    "--idle-ms".into(),
                    "2000".into(),
                    "--timeout".into(),
                    timeout_attr(step)?.to_string(),
                ]);
            }
            Ok(calls)
        }
        "signal" => {
            let name = text_attr(step, "emit")?.ok_or("signal step needs emit")?;
            let mut args = vec![
                "signal".into(),
                "emit".into(),
                text(name)?,
                "-n".into(),
                session,
            ];
            if let Some(to) = text_attr(step, "to")? {
                let to = text(to)?;
                args.push("--to".into());
                args.push(ctx.sessions.get(&to).cloned().unwrap_or(to));
            } else if bool_attr(step, "all")? {
                args.push("--all".into());
            }
            if let Some(body) = text_attr(step, "text")? {
                args.push("--text".into());
                args.push(text(body)?);
            }
            Ok(vec![args])
        }
        other => Err(format!("{other} step is not executed here")),
    }
}

/// Run one `mount` hook against a session that is up.
pub fn mount(ctx: &mut Ctx, hook: &LifecycleHook) -> Result<(), String> {
    for step in &hook.steps {
        let calls = if step.kind == "relation" {
            let target = text_attr(step, "target")?.ok_or("relation step needs target")?;
            let target = render(ctx, target)?;
            let target = ctx.sessions.get(&target).cloned().unwrap_or(target);
            let kind = text_attr(step, "kind")?
                .map(|t| render(ctx, t))
                .transpose()?
                .unwrap_or_else(|| "depends_on".to_owned());
            vec![vec![
                "relation".into(),
                "add".into(),
                ctx.session.to_owned(),
                kind,
                target,
            ]]
        } else {
            session_calls(ctx, step, &|t| render(ctx, t))?
        };
        for call in calls {
            h1(ctx, &call)?;
        }
    }
    Ok(())
}

/// The unmount calls for a session, rendered now from literal text only.
pub fn unmount_calls(ctx: &Ctx, hook: &LifecycleHook) -> Result<Vec<UnmountCall>, String> {
    let mut out = Vec::new();
    // `release` calls are added once setup has claimed what they free.
    for step in hook.steps.iter().filter(|s| s.kind != "release") {
        for args in session_calls(ctx, step, &|t: &Templ| Ok(t.display()))? {
            out.push(UnmountCall {
                args,
                session: ctx.session.to_owned(),
            });
        }
    }
    Ok(out)
}

/// Where `up` keeps the unmount calls of a run for `down`.
pub fn unmount_path(run_dir: &Path) -> std::path::PathBuf {
    run_dir.join("unmount.json")
}

/// The session an unmount call is for: every call names it with `-n`.
fn call_session(call: &UnmountCall) -> Option<&str> {
    if !call.session.is_empty() {
        return Some(&call.session);
    }
    let at = call.args.iter().position(|a| a == "-n")?;
    call.args.get(at + 1).map(String::as_str)
}

fn is_release(call: &UnmountCall) -> bool {
    call.args.first().is_some_and(|a| a == "release")
}

/// Run the kept unmount calls of every session of a run (`down`). Never fails: each problem
/// becomes one report line.
/// Its `release` calls are left: `down` releases the whole run once the sessions are stopped.
pub fn run_unmount(runner: &dyn crate::cli::LabRunner, run_dir: &Path) -> Vec<String> {
    take_and_run(runner, run_dir, &|call| !is_release(call))
}

/// Run the kept unmount calls of one session: `reap` stopping a finished session, or `guard`
/// giving up on one. Those calls are taken out of the snapshot first, so `down` does not run
/// them a second time.
pub fn run_unmount_for(
    runner: &dyn crate::cli::LabRunner,
    run_dir: &Path,
    session: &str,
) -> Vec<String> {
    take_and_run(runner, run_dir, &|call| {
        !is_release(call) && call_session(call) == Some(session)
    })
}

/// Run one session's unmount `release` calls, once `reap` has stopped it: what it claimed goes
/// back before the rest of the run is done.
pub fn release_for(
    runner: &dyn crate::cli::LabRunner,
    run_dir: &Path,
    session: &str,
) -> Vec<String> {
    take_and_run(runner, run_dir, &|call| {
        is_release(call) && call_session(call) == Some(session)
    })
}

/// Take the calls `pick` selects out of the snapshot, then run them, under a lock beside it so a
/// `reap` and a `down` of the same run never both run a call. Each call runs at most once: the
/// snapshot is rewritten before they run. Unmount never blocks cleanup, so a lock or a rewrite
/// that fails is reported and the calls still run.
fn take_and_run(
    runner: &dyn crate::cli::LabRunner,
    run_dir: &Path,
    pick: &dyn Fn(&UnmountCall) -> bool,
) -> Vec<String> {
    let path = unmount_path(run_dir);
    if !path.exists() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    // Never removed, like the registry lock: removing it would let two holders lock two files.
    let lock_path = run_dir.join("unmount.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .and_then(|f| f.lock().map(|()| f));
    if let Err(e) = &lock {
        lines.push(format!(
            "unmount: running without the lock {} ({e})",
            lock_path.display()
        ));
    }
    let calls: Vec<UnmountCall> = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(calls) => calls,
            Err(e) => {
                lines.push(format!(
                    "unmount skipped: {} is malformed ({e})",
                    path.display()
                ));
                return lines;
            }
        },
        Err(_) => return lines, // taken by whoever held the lock before us
    };
    let (mine, rest): (Vec<UnmountCall>, Vec<UnmountCall>) =
        calls.into_iter().partition(|c| pick(c));
    if mine.is_empty() {
        return lines;
    }
    let kept = if rest.is_empty() {
        std::fs::remove_file(&path).map_err(|e| e.to_string())
    } else {
        write_atomic(&path, &rest)
    };
    if let Err(e) = kept {
        lines.push(format!(
            "unmount: could not update {} ({e}); its calls may run again on down",
            path.display()
        ));
    }
    for call in mine {
        let refs: Vec<&str> = call.args.iter().map(String::as_str).collect();
        match runner.h1(&refs) {
            Ok(_) => lines.push(format!("unmount: {}", summary(&call.args))),
            Err(e) => lines.push(format!("unmount abandoned: {} ({e})", summary(&call.args))),
        }
    }
    drop(lock);
    lines
}

/// Write the whole snapshot to a side file and rename it over, so a reader never sees half.
pub fn write_atomic(path: &Path, calls: &[UnmountCall]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(calls).map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()
    });
    match written.and_then(|()| std::fs::rename(&tmp, path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("write {}: {e}", path.display()))
        }
    }
}

fn summary(args: &[String]) -> String {
    match args.first().map(String::as_str) {
        Some("send") => format!("send to {}", args.get(2).map_or("?", String::as_str)),
        Some("wait") => format!("wait for {}", args.get(2).map_or("?", String::as_str)),
        Some("signal") => format!("signal {}", args.get(2).map_or("?", String::as_str)),
        Some("release") => format!(
            "release {} {}",
            args.get(4).map_or("?", String::as_str),
            args.get(6).map_or("?", String::as_str)
        ),
        _ => args.join(" "),
    }
}
