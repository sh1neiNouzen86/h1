//! One daemon per scope. A single thread owns the mux; HTTP, PTY and probe
//! threads only queue messages for it.

use crate::client::{Info, info_file};
use crate::mem;
use crate::mux::{Mux, MuxMsg, SpawnSpec};
use crate::plan::{self, Plan};
use crate::run::{Probed, Run};
use crate::scope;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Response, Server};

pub(crate) const CANVAS: &str = include_str!("canvas.html");
const QUEUE: usize = 64;
const TICK: Duration = Duration::from_millis(100);
const MAX_BODY: u64 = 4 << 20;

pub enum Msg {
    Mux(MuxMsg),
    Probe(Probed),
    Acp(String, crate::acp::Out),
    Indexed(String, Result<usize, String>),
    Api {
        path: String,
        body: Value,
        reply: Sender<Result<Value, String>>,
    },
}

/// What the indexer has to make findable.
enum IndexJob {
    Unit(crate::units::Finished),
    /// A new version: `unit.attempt@id`, and what it did.
    Version {
        label: String,
        text: String,
    },
}

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Why the daemon is stopping.
#[derive(Clone, Copy)]
enum End {
    /// `h1 down`.
    Down,
    /// A shutdown, a logout, a `kill`.
    Signal,
    /// Nothing was left to run.
    Idle,
}

struct Daemon {
    scope: PathBuf,
    mux: Mux,
    queue: SyncSender<Msg>,
    run: Option<Run>,
    endpoint: Arc<crate::endpoint::Endpoint>,
    stopping: Option<Instant>,
    remembered: String,
    /// Done units carried by `h1 unpack`, waiting for a matching `h1 up`.
    carried: Option<(Vec<String>, String)>,
    /// A recorded run that could not be resumed, kept as it was, and why.
    stuck: Option<(Record, String)>,
    /// The run came back from the record, and the `h1 up` that started this
    /// daemon for it may still arrive.
    resumed: bool,
    /// The record stays for the next daemon.
    kept: bool,
    stop_secrets: Vec<String>,
    outbox: Sender<crate::outbox::Msg>,
    acp: std::sync::mpsc::Sender<(String, crate::acp::Out)>,
    recall: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<crate::recall::Recall>>>>,
    indexer: Option<std::sync::mpsc::Sender<IndexJob>>,
    /// New versions from the writer thread. Unbounded, so it never waits
    /// for a loop that may be waiting for it.
    made: Option<Receiver<crate::versions::Made>>,
    /// Finished units handed to the indexer and not yet dealt with.
    indexing: Arc<AtomicUsize>,
    /// When something last ran or somebody last asked.
    quiet: Instant,
}

/// Requests being answered now, and whether any came since the last look.
static OPEN: AtomicUsize = AtomicUsize::new(0);
static ASKED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Record {
    pub(crate) plan: Option<(PathBuf, crate::env::Vars)>,
    done: Vec<String>,
    /// Process id and its start time, so a reused id is left alone.
    hosted: Vec<(u32, u64)>,
    /// Digest of the plan file as `h1 up` saw it.
    #[serde(default)]
    pub(crate) digest: String,
    /// The boot the hosted processes belong to.
    #[serde(default)]
    boot: String,
}

impl Record {
    /// The units that won, without the marks kept beside their names.
    pub(crate) fn done_units(&self) -> Vec<String> {
        let names = self.done.iter().filter(|n| !n.starts_with('@'));
        names.cloned().collect()
    }
}

/// The last state written for a scope. Reads only.
pub(crate) fn record(state_dir: &Path) -> Option<Record> {
    let text = crate::outbox::recover(&state_dir.join("events")).state?;
    serde_json::from_str(&text).ok()
}

/// Whether the record is damaged and nothing of it reads.
pub fn record_lost(state_dir: &Path) -> bool {
    record(state_dir).is_none() && !crate::outbox::damaged(&state_dir.join("events")).is_empty()
}

/// Whether the last state holds a plan to resume, or processes left to end.
pub fn resumable(state_dir: &Path) -> bool {
    record(state_dir).is_some_and(|r| r.plan.is_some() || !r.hosted.is_empty())
}

fn boot_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id");
        id.unwrap_or_default().trim().to_owned()
    })
}

/// A live process: its pid, group, session and start time (Linux).
fn facts(pid: u32) -> Option<(u32, u32, u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    if matches!(*fields.first()?, "Z" | "X") {
        return None;
    }
    let number = |at: usize| -> Option<u32> { fields.get(at)?.parse().ok() };
    let start = fields.get(19)?.parse().ok()?;
    Some((pid, number(2)?, number(3)?, start))
}

/// What a dead daemon's processes left running: each one it hosted, and
/// whatever still sits in its group or session, even with the leader gone.
pub(crate) fn leftovers(record: &Record) -> Vec<u32> {
    // Nothing outlives a reboot: the same number would be another process.
    if record.hosted.is_empty() || (!record.boot.is_empty() && record.boot != boot_id()) {
        return Vec::new();
    }
    let all: Vec<_> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| facts(e.file_name().to_str()?.parse().ok()?))
        .collect();
    let mut left = Vec::new();
    for &(leader, was) in &record.hosted {
        // The number names another process now, so the old group is gone.
        if started(leader).is_some_and(|now| now != was) {
            continue;
        }
        let ours = all.iter().filter(|&&(pid, group, session, start)| {
            (pid == leader || group == leader || session == leader)
                && start >= was
                && pid != std::process::id()
        });
        left.extend(ours.map(|p| p.0));
    }
    left.sort_unstable();
    left.dedup();
    left
}

/// Kill the leftovers and wait for them to be gone: a port or a lock is free
/// only then. Returns those found.
fn end_leftovers(record: &Record) -> Vec<u32> {
    let found = leftovers(record);
    let until = Instant::now() + Duration::from_secs(3);
    let mut left = found.clone();
    while !left.is_empty() && Instant::now() < until {
        for &pid in &left {
            // SAFETY: signalling a process id; a stale one is refused.
            #[cfg(unix)]
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
        left = leftovers(record);
    }
    found
}

/// Whether a daemon holds the scope, and its pid where the kernel says.
pub(crate) fn holder(state_dir: &Path) -> Option<Option<u32>> {
    let lock = std::fs::File::open(state_dir.join("daemon.lock")).ok()?;
    if lock.try_lock_shared().is_ok() {
        return None;
    }
    #[cfg(unix)]
    let inode = lock
        .metadata()
        .map(|m| std::os::unix::fs::MetadataExt::ino(&m))
        .ok();
    #[cfg(not(unix))]
    let inode: Option<u64> = None;
    let locks = std::fs::read_to_string("/proc/locks").unwrap_or_default();
    let pid = locks.lines().find_map(|line| -> Option<u32> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let on = fields.get(5)?.rsplit(':').next()?.parse().ok();
        if fields.get(1) != Some(&"FLOCK") || on != inode {
            return None;
        }
        fields.get(4)?.parse().ok()
    });
    Some(pid)
}

/// `h1 down` with no daemon to tell: end what a dead one left and see that
/// nothing resumes by itself. Done units are kept for the next `h1 up`;
/// asked again, they are dropped too. Says what it did.
pub fn tidy(scope: &Path) -> Result<Vec<String>, String> {
    let state = scope::state_dir(scope);
    let events = state.join("events");
    if std::env::var_os("H1_UNIT").is_some() || !events.is_dir() {
        return Ok(Vec::new());
    }
    let lock = std::fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("daemon.lock"))
        .map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err(
            "a daemon holds this scope but does not answer; `h1 doctor` says how to stop it".into(),
        );
    }
    let record = record(&state);
    let waiting = record
        .as_ref()
        .is_some_and(|r| r.plan.is_some() || !r.hosted.is_empty());
    let record = record.filter(|r| waiting || !r.done_units().is_empty());
    if record.is_none() && crate::outbox::damaged(&events).is_empty() {
        return Ok(Vec::new());
    }
    let (outbox, recovered) = crate::outbox::Outbox::start(&events, Box::new(Vec::new))
        .map_err(|e| format!("{}: {e}", events.display()))?;
    let mut said: Vec<String> = recovered
        .aside
        .iter()
        .map(|p| format!("set a damaged record aside as {}", p.display()))
        .collect();
    if let Some(mut record) = record {
        let ended = end_leftovers(&record);
        if !ended.is_empty() {
            said.push(format!(
                "ended {} processes a dead daemon left",
                ended.len()
            ));
        }
        let done = record.done_units().join(", ");
        if waiting {
            record.plan = None;
            record.hosted.clear();
            said.push("the recorded run will not resume by itself".into());
            if !done.is_empty() {
                said.push(format!(
                    "done units are kept for the next h1 up of its plan: {done} (h1 down again forgets them)"
                ));
            }
        } else {
            record.done.clear();
            record.digest.clear();
            said.push(format!(
                "forgot the done units kept for the next h1 up: {done}"
            ));
        }
        let text = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        let _ = outbox.sender().send(crate::outbox::Msg::State(text));
    }
    outbox.close();
    Ok(said)
}

/// When a process started, in clock ticks since boot (Linux).
fn started(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

fn text(body: &Value, key: &str) -> Result<String, String> {
    body[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("`{key}` is missing"))
}

/// The bytes a named key sends.
pub fn key_bytes(name: &str) -> Option<&'static [u8]> {
    Some(match name.to_ascii_lowercase().as_str() {
        "enter" => b"\r",
        "tab" => b"\t",
        "esc" | "escape" => b"\x1b",
        "space" => b" ",
        "backspace" => b"\x7f",
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "c-c" => b"\x03",
        "c-d" => b"\x04",
        "c-u" => b"\x15",
        _ => return None,
    })
}

impl Daemon {
    fn api(&mut self, path: &str, body: Value) -> Result<Value, String> {
        match path {
            "ping" => Ok(json!({ "scope": self.scope, "stopping": self.stopping.is_some() })),
            "run" | "up" if self.stopping.is_some() => Err("h1 is stopping".into()),
            "run" => {
                let spec: SpawnSpec = serde_json::from_value(body).map_err(|e| e.to_string())?;
                let name = spec.name.clone();
                let id = self.mux.spawn(spec)?;
                Ok(json!({ "id": id, "name": name }))
            }
            "send" => {
                let name = text(&body, "name")?;
                let mut data = text(&body, "text")?.into_bytes();
                let enter = body["enter"].as_bool().unwrap_or(false);
                if enter {
                    self.mux.send(&name, &data)?;
                    data = b"\r".to_vec();
                }
                self.mux.send(&name, &data)?;
                // What was told to a unit outlives it: the next try reads it in
                // the job's notes. Other terminals have none, so this is a no-op.
                // Only a send that presses Enter is kept: the canvas types one
                // keystroke at a time without Enter, and keeping those would
                // push the job's real notes out.
                let told = body["text"].as_str().unwrap_or_default().trim();
                if enter
                    && !told.is_empty()
                    && let Some(run) = &mut self.run
                {
                    let _ = run.note(&name, &format!("Sent to you with h1 send: {told}"));
                }
                Ok(json!({}))
            }
            "key" => {
                let key = text(&body, "key")?;
                let bytes = key_bytes(&key).ok_or_else(|| format!("unknown key {key}"))?;
                self.mux.send(&text(&body, "name")?, bytes)?;
                Ok(json!({}))
            }
            "kill" => {
                let name = text(&body, "name")?;
                let pane = self.mux.named(&name).filter(|p| p.alive());
                let id = pane.ok_or_else(|| format!("no running pane {name}"))?.id;
                self.mux.kill(id, "KIA: killed by hand");
                Ok(json!({}))
            }
            "resize" => {
                let size = |k: &str| {
                    let n = body[k].as_u64().and_then(|n| u16::try_from(n).ok());
                    n.ok_or_else(|| format!("{k} must be a number"))
                };
                self.mux
                    .resize(&text(&body, "name")?, size("cols")?, size("rows")?)?;
                Ok(json!({}))
            }
            "screen" => {
                let name = text(&body, "name")?;
                let secrets = self.screen_secrets();
                let pane = self.mux.named(&name);
                let pane = pane.ok_or_else(|| format!("no pane named {name}"))?;
                let shown = json!({ "text": pane.shown_text(&secrets), "alive": pane.alive() });
                Ok(self.redacted(shown))
            }
            "up" => {
                let plan: Plan = serde_json::from_value(body).map_err(|e| e.to_string())?;
                if let Some(run) = self.run.as_ref().filter(|r| r.active()) {
                    let same = run.plan.file == plan.file
                        && run.plan.digest == plan.digest
                        && run.plan.vars == plan.vars;
                    if std::mem::take(&mut self.resumed) && same {
                        return Ok(json!({ "resumed": true }));
                    }
                    return Err(format!(
                        "{} is already up; `h1 down` first",
                        run.plan.file.display()
                    ));
                }
                let mut secrets = self.secrets();
                secrets.extend(plan.secrets.iter().cloned());
                retire_units(&self.scope, &secrets)?;
                self.mux
                    .event("plan", "", format!("up {}", plan.file.display()));
                std::thread::spawn(crate::logs::pack_pending);
                let restore = match (self.stuck.take(), self.carried.take()) {
                    // A run that could not resume: its done units stand for
                    // the same plan file, however it was put right.
                    (Some((record, _)), _)
                        if record.plan.as_ref().is_some_and(|p| p.0 == plan.file) =>
                    {
                        Some(record.done)
                    }
                    (None, Some((done, digest))) if digest.is_empty() || digest == plan.digest => {
                        Some(done)
                    }
                    (None, None) => None,
                    _ => {
                        self.mux.event(
                            "plan",
                            "",
                            "the plan is not the one they were done for, so kept done units are dropped",
                        );
                        None
                    }
                };
                self.resumed = false;
                self.start(plan);
                let mut kept = Vec::new();
                if let (Some(done), Some(run)) = (restore, &mut self.run) {
                    run.units.restore(&done);
                    kept = done.into_iter().filter(|n| !n.starts_with('@')).collect();
                }
                Ok(json!({ "kept": kept }))
            }
            "done" => {
                let unit = text(&body, "unit")?;
                let run = self.run.as_mut().ok_or("no plan is up")?;
                Ok(json!({ "text": run.done(&unit)? }))
            }
            "note" => {
                let unit = text(&body, "unit")?;
                let note = body.get("text").and_then(Value::as_str).unwrap_or("");
                let run = self.run.as_mut().ok_or("no plan is up")?;
                Ok(json!({ "text": run.note(&unit, note)? }))
            }
            "queue" => {
                let production = text(&body, "production")?;
                let queue = body["queue"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or("queue must be a number")?;
                let run = self.run.as_mut().ok_or("no plan is up")?;
                Ok(json!({ "text": run.set_queue(&production, queue)? }))
            }
            "unit" => {
                if let Some(run) = &mut self.run {
                    run.units.report(&mut self.mux, &body);
                }
                Ok(json!({}))
            }
            "mem" => {
                let mcp = self
                    .endpoint
                    .pool()
                    .map(|pool| pool.pids())
                    .unwrap_or_default();
                let acp = self
                    .run
                    .as_ref()
                    .and_then(|r| r.units.agents.as_ref())
                    .map(|agents| agents.pids())
                    .unwrap_or_default();
                Ok(mem::report(&self.mux, &mcp, &acp))
            }
            "state" => {
                let state = self.state(&body);
                let mut shown = self.redacted(state);
                // Added after masking: a colour is no secret, and masking one breaks the page.
                shown["theme"] = theme();
                Ok(shown)
            }
            "feed" => {
                let units = scope::state_dir(&self.scope).join("units");
                let entries = crate::feed::read(&units, &self.secrets());
                Ok(self.redacted(json!({ "entries": entries })))
            }
            "down" => {
                self.stop(End::Down);
                Ok(json!({}))
            }
            other => Err(format!("unknown request {other}")),
        }
    }

    fn secrets(&self) -> Vec<String> {
        let own = std::env::vars()
            .filter(|(k, v)| v.len() >= 6 && crate::env::is_secret(k, v))
            .map(|(_, v)| v);
        let plan = self.run.iter().flat_map(|r| r.plan.secrets.clone());
        let held = self.run.iter().flat_map(|r| r.units.held());
        own.chain(plan).chain(held).collect()
    }

    /// What to mask on a screen. A dead unit's screen still shows the key it
    /// held, so values hidden earlier count too.
    fn screen_secrets(&self) -> Vec<String> {
        let mut secrets = self.secrets();
        secrets.extend(self.mux.bus.hidden());
        secrets
    }

    /// Take every secret value out of something about to be shown.
    fn redacted(&self, shown: Value) -> Value {
        redact(shown, &self.secrets())
    }

    /// Everything a viewer needs. A screen is sent only if it changed since
    /// the revision the viewer already has.
    fn state(&mut self, body: &Value) -> Value {
        let known: HashMap<u64, u64> = body["known"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.parse().ok()?, v.as_u64()?)))
                    .collect()
            })
            .unwrap_or_default();
        let screens = body["screens"].as_bool().unwrap_or(false);
        let since = body["since"].as_u64().unwrap_or(0);
        // A viewer that just typed asks for that one terminal alone.
        let only = body["only"].as_u64();
        // A viewer names the terminals it can see: only those send a screen.
        let want: Option<HashSet<u64>> = body["want"]
            .as_array()
            .map(|ids| ids.iter().filter_map(Value::as_u64).collect());
        let secrets = self.screen_secrets();
        let panes: Vec<Value> = self
            .mux
            .panes
            .iter_mut()
            .filter(|p| only.is_none_or(|id| p.id == id))
            .map(|p| {
                let mut out = json!({
                    "id": p.id, "name": p.name, "cols": p.cols, "rows": p.rows,
                    "exit": p.exit, "note": p.note, "rev": p.rev, "pid": p.pid,
                    "quiet": p.quiet().as_secs(), "age": p.started.elapsed().as_secs(),
                    "command": p.argv.first(), "tag": p.tag,
                });
                if screens
                    && want.as_ref().is_none_or(|w| w.contains(&p.id))
                    && known.get(&p.id) != Some(&p.rev)
                {
                    out["screen"] = json!(p.shown(&secrets));
                }
                out
            })
            .collect();
        let events = self.mux.bus.since(since).events;
        let run = self.run.as_ref().map(Run::status);
        let stuck = self
            .stuck
            .as_ref()
            .map(|(record, why)| json!({ "file": record.plan.as_ref().map(|p| &p.0), "why": why }));
        json!({
            "scope": self.scope, "panes": panes, "events": events, "run": run,
            "stuck": stuck, "fronts": fronts(&self.scope),
        })
    }

    fn start(&mut self, plan: Plan) {
        if let Ok(mut slot) = self.recall.lock() {
            *slot = None;
        }
        self.indexer = None;
        let embedder = plan.embedder.clone();
        let queue = self.queue.clone();
        let units = scope::state_dir(&self.scope).join("units");
        let pool = if plan.mcps.is_empty() {
            None
        } else {
            // Each server gets the secrets its own block lists; its `env` wins.
            let mut mcps = plan.mcps.clone();
            for mcp in &mut mcps {
                for name in &mcp.secrets {
                    if let Some(value) = plan.granted.get(name) {
                        mcp.env.entry(name.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
            Some(crate::mcp::Pool::new(
                mcps,
                plan.scope.clone(),
                plan.env.clone(),
                self.mux.bus.clone(),
            ))
        };
        self.run = Some(Run::new(
            plan,
            units,
            Arc::new(move |p| {
                let _ = queue.send(Msg::Probe(p));
            }),
        ));
        let endpoint = self.endpoint.clone();
        let secrets = self.secrets();
        if let Some(run) = &mut self.run {
            run.units.endpoint = Some(endpoint);
            let (tell, made) = channel();
            self.made = Some(made);
            run.units.versions = crate::versions::GitVersions::open_for(&self.scope, secrets)
                .ok()
                .map(|s| {
                    crate::versions::Writer::start_with(std::sync::Arc::new(s), move |made| {
                        let _ = tell.send(made);
                    })
                });
            run.units.agents = Some(crate::agents::Agents::new(self.acp.clone()));
        }
        self.endpoint.set(pool);
        self.mux.bus.hide(self.secrets());
        if let Some(embedder) = embedder {
            let secrets = self.secrets();
            let (indexer, finished) = channel::<IndexJob>();
            self.indexer = Some(indexer);
            let recall = self.recall.clone();
            let queue = self.queue.clone();
            let dir = scope::state_dir(&self.scope).join("recall");
            let pending = self.indexing.clone();
            std::thread::spawn(move || {
                // An earlier plan's indexer may hold the store until its last unit is in.
                let mut opened = crate::recall::Recall::open(&dir, embedder.clone());
                for _ in 0..60 {
                    if !matches!(&opened, Err(e) if e == "Locked") {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    opened = crate::recall::Recall::open(&dir, embedder.clone());
                }
                match opened {
                    Ok(opened) => {
                        let opened = Arc::new(opened);
                        if let Ok(mut slot) = recall.lock() {
                            *slot = Some(opened.clone());
                        }
                        for job in finished {
                            let (label, text) = match job {
                                IndexJob::Unit(unit) => {
                                    let text = if unit.said.is_empty() {
                                        crate::recall::transcript(&unit.dir)
                                    } else {
                                        Some(unit.said)
                                    };
                                    (unit.label, text)
                                }
                                IndexJob::Version { label, text } => (label, Some(text)),
                            };
                            if let Some(text) = text.filter(|t| !t.is_empty()) {
                                let outcome = opened.index(&label, &text, &secrets);
                                let _ = queue.send(Msg::Indexed(label, outcome));
                            }
                            pending.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    Err(e) => {
                        let _ = queue.send(Msg::Indexed(String::new(), Err(e)));
                        for _ in finished {
                            pending.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                }
            });
        }
    }

    /// Say each new version on the bus, and make it findable.
    fn note_versions(&mut self) {
        let Some(made) = &self.made else { return };
        for v in made.try_iter().collect::<Vec<_>>() {
            let id = v.id.to_string();
            let detail = if v.new {
                format!("{id} {}", v.why)
            } else {
                format!("{id} {} (in this version)", v.why)
            };
            self.mux.event("version", &v.who.unit, detail);
            if !v.new {
                continue;
            }
            let (Some(indexer), Some(diff)) = (&self.indexer, v.diff) else {
                continue;
            };
            let job = IndexJob::Version {
                label: format!("{}.{}@{id}", v.who.unit, v.who.attempt),
                text: format!("version {id}: {}\n{diff}", v.why),
            };
            self.indexing.fetch_add(1, Ordering::SeqCst);
            if indexer.send(job).is_err() {
                self.indexing.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Keep on disk what a next daemon would need: the plan's file, which units
    /// won, and the processes hosted. No environment, so no secrets.
    fn remember(&mut self) {
        let (plan, done, digest) = match (&self.run, &self.stuck, &self.carried) {
            (Some(r), ..) => (
                Some((r.plan.file.clone(), r.plan.vars.clone())),
                r.units.done_names(),
                r.plan.digest.clone(),
            ),
            (None, Some((r, _)), _) => (r.plan.clone(), r.done.clone(), r.digest.clone()),
            (None, None, Some((done, digest))) => (None, done.clone(), digest.clone()),
            (None, None, None) => Default::default(),
        };
        let record = Record {
            plan,
            done,
            digest,
            boot: boot_id().to_owned(),
            // Terminals and pool servers: whatever the next daemon must end.
            hosted: self
                .mux
                .panes
                .iter()
                .filter(|p| p.alive())
                .filter_map(|p| p.pid)
                .chain(
                    self.endpoint
                        .pool()
                        .map(|pool| pool.pids())
                        .unwrap_or_default(),
                )
                .chain(
                    self.run
                        .as_ref()
                        .and_then(|r| r.units.agents.as_ref())
                        .map(|agents| agents.pids())
                        .unwrap_or_default(),
                )
                .filter_map(|pid| Some((pid, started(pid)?)))
                .collect(),
        };
        let Ok(text) = serde_json::to_string(&record) else {
            return;
        };
        if text != self.remembered
            && self
                .outbox
                .send(crate::outbox::Msg::State(text.clone()))
                .is_ok()
        {
            self.remembered = text;
        }
    }

    /// Tool calls started since the last fresh plan that nothing answered.
    /// An "unknown" left by an earlier recovery does not answer its call.
    fn unanswered(
        events: &[crate::bus::Event],
    ) -> Vec<(
        String, /*unit*/
        u64,    /*seq*/
        String, /*server.tool*/
    )> {
        let start = events
            .iter()
            .enumerate()
            .rposition(|(i, e)| e.kind == "plan" && (i == 0 || events[i - 1].kind != "resumed"))
            .unwrap_or(0);
        let events = &events[start..];
        events
            .iter()
            .enumerate()
            .filter(|(i, e)| {
                e.kind == "started"
                    && !events[i + 1..].iter().any(|a| {
                        matches!(a.kind.as_str(), "call_done" | "failed" | "unknown")
                            && !(a.kind == "unknown" && a.detail.ends_with(" (h1 died)"))
                            && a.detail
                                .split_whitespace()
                                .nth(1)
                                .and_then(|word| word.strip_prefix('#'))
                                .and_then(|n| n.parse::<u64>().ok())
                                == Some(e.seq)
                    })
            })
            .map(|(_, e)| (e.pane.clone(), e.seq, e.detail.clone()))
            .collect()
    }

    /// After a daemon that died: end what it left running and build its plan
    /// again from this daemon's environment.
    fn recover(&mut self, state: Option<String>) {
        let Some(record) = state.and_then(|t| serde_json::from_str::<Record>(&t).ok()) else {
            return;
        };
        for pid in end_leftovers(&record) {
            self.mux.event(
                "orphan",
                "",
                format!("ended process {pid} left by the last daemon"),
            );
        }
        let Some((path, vars)) = record.plan.clone() else {
            // Seeded by `h1 unpack`, or by `h1 down` after a crash: nothing
            // resumes by itself, but the done units wait for the next `h1 up`.
            if !record.done.is_empty() {
                self.carried = Some((record.done, record.digest));
            }
            return;
        };
        let process = std::env::vars().collect();
        let built = std::fs::read_to_string(&path)
            .map_err(|e| vec![e.to_string()])
            .and_then(|text| {
                plan::build(plan::Input {
                    file: &path,
                    text: &text,
                    scope: &self.scope,
                    process: &process,
                    vars: &vars,
                    probe: true,
                })
            });
        // Nobody can type a passphrase here, so only a kept one opens the
        // store, and only for the plan as it stood at `h1 up`.
        let built = built.and_then(|(mut plan, _)| {
            if !plan.locked.is_empty() {
                if record.digest != plan.digest {
                    return Err(vec![
                        "the plan changed since `h1 up`, so its secrets stay locked (run `h1 up` again)"
                            .to_string(),
                    ]);
                }
                let store = crate::secrets::Store::at(&scope::home());
                let values = store.open(&plan.locked, false);
                plan.unlock(values.map_err(|e| vec![format!("{e} (run `h1 up` again)")])?);
            }
            Ok(plan)
        });
        match built {
            Ok(plan) => {
                let events = self.mux.bus.since(0).events;
                let calls = Self::unanswered(&events);
                self.mux.event(
                    "resumed",
                    "",
                    format!("{} after the daemon died", path.display()),
                );
                self.start(plan);
                self.resumed = true;
                if let Some(run) = &mut self.run {
                    run.units.restore(&record.done);
                    for (unit, seq, tool) in &calls {
                        let detail = format!("{tool} #{seq} (h1 died)");
                        let already = events
                            .iter()
                            .any(|e| e.kind == "unknown" && &e.pane == unit && e.detail == detail);
                        if !already {
                            self.mux.event("unknown", unit, detail);
                        }
                    }
                    run.units.unsure(&calls);
                }
            }
            Err(problems) => {
                let why = problems.join("; ");
                self.mux.event(
                    "failed",
                    "",
                    format!("cannot resume: {why}; its done units are kept"),
                );
                self.stuck = Some((record, why));
            }
        }
    }

    fn stop(&mut self, end: End) {
        if self.stopping.is_none() {
            // Only `h1 down`, or a run coming to its end, drops the record. A
            // signal (a shutdown, a logout, a kill) keeps it, as a crash does.
            let waiting = self.stuck.is_some() || self.carried.is_some();
            self.kept = match end {
                End::Down => false,
                End::Signal => waiting || self.run.as_ref().is_some_and(|r| !r.over()),
                End::Idle => waiting && self.run.is_none(),
            };
            if self.kept {
                self.remember();
            } else {
                (self.stuck, self.carried) = (None, None);
                let empty = Record {
                    plan: None,
                    done: Vec::new(),
                    hosted: Vec::new(),
                    digest: String::new(),
                    boot: String::new(),
                };
                if let Ok(text) = serde_json::to_string(&empty) {
                    let _ = self.outbox.send(crate::outbox::Msg::State(text));
                }
            }
            if let Some(run) = &self.run {
                run.units.save_screens(&mut self.mux);
                if let Some(w) = &run.units.versions {
                    w.flush();
                }
            }
            self.stop_secrets = self.secrets();
            // Drop the run first, or it would restart what is being killed.
            self.run = None;
            self.endpoint.set(None);
            self.mux.kill_all();
            self.stopping = Some(Instant::now() + Duration::from_secs(6));
        }
    }

    /// Something of H1 is running or still to run, or someone is looking.
    fn busy(&self) -> bool {
        // The app and canvases ask every few seconds, which would keep every
        // finished run up, and on screen, for as long as they are open.
        let looked = ASKED.swap(false, Ordering::SeqCst) || OPEN.load(Ordering::SeqCst) > 0;
        (looked && !self.run.as_ref().is_some_and(Run::over))
            || self.indexing.load(Ordering::SeqCst) > 0
            || self.run.as_ref().is_some_and(Run::active)
            || self.mux.panes.iter().any(|p| p.alive())
    }

    fn run(mut self, queue: Receiver<Msg>) -> (PathBuf, Vec<String>, bool) {
        let mut next = Instant::now();
        loop {
            match queue.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(Msg::Mux(m)) => self.mux.handle(m),
                Ok(Msg::Probe(p)) => {
                    if let Some(run) = &mut self.run {
                        run.probed(&mut self.mux, p);
                    }
                }
                Ok(Msg::Acp(owner, out)) => {
                    if let Some(run) = &mut self.run {
                        run.units.acp(&mut self.mux, &owner, out);
                    }
                }
                Ok(Msg::Api { path, body, reply }) => {
                    let _ = reply.send(self.api(&path, body));
                }
                Ok(Msg::Indexed(label, outcome)) => match outcome {
                    Ok(n) => self.mux.event("indexed", &label, format!("{n} passages")),
                    Err(e) => self.mux.event("index_failed", &label, e),
                },
                Err(_) => {}
            }
            if Instant::now() >= next {
                next = Instant::now() + TICK;
                if STOP.load(Ordering::SeqCst) {
                    self.stop(End::Signal);
                }
                if let Some(run) = &mut self.run {
                    run.tick(&mut self.mux);
                    let finished = std::mem::take(&mut run.units.finished);
                    if let Some(indexer) = &self.indexer {
                        for unit in finished {
                            self.indexing.fetch_add(1, Ordering::SeqCst);
                            if indexer.send(IndexJob::Unit(unit)).is_err() {
                                self.indexing.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                    }
                }
                self.note_versions();
                self.mux.tick();
                if self.stopping.is_none() {
                    self.remember();
                    if let Some(limit) = crate::scope::idle_limit() {
                        if self.busy() {
                            self.quiet = Instant::now();
                        } else if self.quiet.elapsed() >= limit {
                            self.mux.event("idle_stop", "", "nothing is running");
                            self.stop(End::Idle);
                        }
                    }
                }
                if let Some(deadline) = self.stopping
                    && (Instant::now() > deadline || self.mux.panes.iter().all(|p| !p.alive()))
                {
                    let secrets = std::mem::take(&mut self.stop_secrets);
                    return (self.scope.clone(), secrets, self.kept);
                }
            }
        }
    }
}

/// A hosted terminal takes about three file handles, and launchers often
/// allow 1024: that ran out near 340 terminals. Raise it as far as allowed.
fn raise_file_limit() {
    #[cfg(unix)]
    // SAFETY: both calls only read or write the struct passed to them.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            limit.rlim_cur = limit.rlim_cur.max(limit.rlim_max.min(65_536));
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

pub(crate) fn redact(shown: Value, secrets: &[String]) -> Value {
    let before = shown.to_string();
    let mut text = before.clone();
    for secret in secrets {
        let quoted = Value::String(secret.clone()).to_string();
        text = text.replace(&quoted[1..quoted.len() - 1], "<secret>");
    }
    if text == before {
        return shown;
    }
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

fn follow(
    req: tiny_http::Request,
    queue: &SyncSender<Msg>,
    bus: &crate::bus::Bus,
    events: &std::path::Path,
    n: u64,
) {
    let page = bus.wait(n, Duration::from_secs(15));
    let mut body = json!({ "events": page.events, "last": page.last, "truncated": page.truncated });
    // The ring dropped what this reader missed, but the outbox may still hold
    // it: serve from disk when it continues exactly where the reader stopped.
    let mut from_disk = false;
    if page.truncated && n <= page.last {
        let mut missed = crate::outbox::read_after(events, n);
        if missed.first().is_some_and(|e| e.seq == n + 1) {
            missed.truncate(4096);
            let last = missed.last().map_or(n, |e| e.seq);
            body = json!({ "events": missed, "last": last, "truncated": false });
            from_disk = true;
        }
    }
    if page.truncated && !from_disk {
        let (reply, answer) = channel();
        let _ = queue.send(Msg::Api {
            path: "state".into(),
            body: json!({}),
            reply,
        });
        if let Ok(Ok(state)) = answer.recv_timeout(Duration::from_secs(20)) {
            body["state"] = state;
        }
    }
    let body = redact(body, &bus.hidden());
    let response = Response::from_string(body.to_string())
        .with_status_code(200)
        .with_header(header("Content-Type", "application/json"))
        .with_chunked_threshold(usize::MAX);
    let _ = req.respond(response);
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static header")
}

fn respond_json(req: tiny_http::Request, status: u16, body: Value) {
    let response = Response::from_string(body.to_string())
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"))
        .with_chunked_threshold(usize::MAX);
    let _ = req.respond(response);
}

/// A unit waits here for its own compact event. Runs on the request thread.
fn unit_follow(req: tiny_http::Request, bus: &crate::bus::Bus, unit: &str, mut n: u64) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let page = bus.wait(n, deadline.saturating_duration_since(Instant::now()));
        let last = page.last;
        let events: Vec<_> = page
            .events
            .into_iter()
            .filter(|e| e.pane == unit && e.kind == "compact")
            .collect();
        n = last;
        if !events.is_empty() || Instant::now() >= deadline {
            let body = redact(json!({ "events": events, "last": last }), &bus.hidden());
            respond_json(req, 200, body);
            return;
        }
    }
}

fn answer(
    mut req: tiny_http::Request,
    token: &str,
    queue: &SyncSender<Msg>,
    bus: &crate::bus::Bus,
    endpoint: &crate::endpoint::Endpoint,
    events: &std::path::Path,
    recall: &std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<crate::recall::Recall>>>>,
) {
    let url = req.url().to_owned();
    if let Some(name) = url.strip_prefix("/mcp/") {
        if name == "h1" {
            endpoint.serve_own(req, |unit, tool, args| {
                let (reply, answer) = channel();
                let _ = queue.send(Msg::Api {
                    path: tool.into(),
                    body: json!({ "unit": unit, "text": args.get("text") }),
                    reply,
                });
                match answer.recv_timeout(Duration::from_secs(20)) {
                    Ok(Ok(v)) => Ok(v
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()),
                    Ok(Err(e)) => Err(e),
                    Err(_) => Err("daemon is busy or stopping".into()),
                }
            });
            return;
        }
        endpoint.serve(req, name, &bus.hidden());
        return;
    }
    if *req.method() == Method::Get && url == "/" {
        let page = Response::from_string(CANVAS)
            .with_header(header("Content-Type", "text/html; charset=utf-8"))
            .with_header(header("Cache-Control", "no-store"));
        let _ = req.respond(page);
        return;
    }
    let unit_follow_since = url.strip_prefix("/v1/unit/follow?since=");
    if (*req.method() == Method::Post && url == "/v1/unit")
        || (*req.method() == Method::Get && unit_follow_since.is_some())
    {
        let bearer = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
            .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
            .map(str::to_owned);
        let Some(unit) = bearer.and_then(|t| endpoint.unit(&t)) else {
            respond_json(req, 401, json!({ "error": "bad unit token" }));
            return;
        };
        if let Some(n) = unit_follow_since {
            unit_follow(req, bus, &unit, n.parse().unwrap_or(0));
            return;
        }
        let mut raw = String::new();
        let read = std::io::Read::read_to_string(
            &mut std::io::Read::take(req.as_reader(), 64 * 1024),
            &mut raw,
        );
        let body = read
            .ok()
            .and_then(|_| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_object);
        let Some(mut body) = body else {
            respond_json(req, 400, json!({ "error": "body must be a JSON object" }));
            return;
        };
        if let Some(object) = body.as_object_mut() {
            object.insert("unit".into(), json!(unit));
        }
        let (reply, answer) = channel();
        let _ = queue.send(Msg::Api {
            path: "unit".into(),
            body,
            reply,
        });
        let (status, body) = match answer.recv_timeout(Duration::from_secs(20)) {
            Ok(Ok(v)) => (200, v),
            Ok(Err(e)) => (400, json!({ "error": e })),
            Err(_) => (500, json!({ "error": "daemon is busy or stopping" })),
        };
        respond_json(req, status, body);
        return;
    }
    let authorised = req
        .headers()
        .iter()
        .any(|h| h.field.equiv("x-h1-token") && h.value.as_str() == token);
    if authorised && let Some(n) = url.strip_prefix("/v1/follow?since=") {
        follow(req, queue, bus, events, n.parse().unwrap_or(0));
        return;
    }
    let unit = if authorised {
        None
    } else {
        req.headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
            .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
            .and_then(|t| endpoint.unit(t))
    };
    let searching_unit = unit.is_some()
        && recall
            .lock()
            .is_ok_and(|slot| slot.as_ref().is_some_and(|r| r.open_to_units()));
    if (authorised || searching_unit) && *req.method() == Method::Post && url == "/v1/find" {
        let mut raw = String::new();
        let read = std::io::Read::read_to_string(
            &mut std::io::Read::take(req.as_reader(), MAX_BODY),
            &mut raw,
        );
        let body = read
            .map_err(|e| e.to_string())
            .and_then(|_| serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string()));
        let (status, body) = match body.and_then(|body| {
            let query = text(&body, "text")?;
            let k = body["k"].as_u64().unwrap_or(5).min(50) as usize;
            Ok((query, k))
        }) {
            Err(e) => (400, json!({ "error": e })),
            Ok((query, k)) => {
                let recall = recall.lock().ok().and_then(|slot| slot.clone());
                match recall {
                    None => (
                        400,
                        json!({ "error": if crate::recall::ENABLED {
                            "no embedder in this plan"
                        } else {
                            crate::recall::OFF
                        } }),
                    ),
                    Some(recall) => match recall.find(&query, k) {
                        Ok(found) => (200, json!({ "found": found })),
                        Err(e) => (400, json!({ "error": e })),
                    },
                }
            }
        };
        respond_json(req, status, body);
        return;
    }
    let result = match url.strip_prefix("/v1/") {
        Some("ping") if unit.is_some() && *req.method() == Method::Post => Ok(json!({})),
        _ if !authorised && unit.is_none() => Err((403, "bad token".to_owned())),
        Some(path)
            if *req.method() == Method::Post
                && (authorised || path == "done" || path == "note") =>
        {
            let mut raw = String::new();
            let read = std::io::Read::read_to_string(
                &mut std::io::Read::take(req.as_reader(), MAX_BODY),
                &mut raw,
            );
            match read
                .map_err(|e| e.to_string())
                .and_then(|_| serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string()))
            {
                Ok(mut body) => {
                    if let Some(unit) = &unit {
                        if let Some(object) = body.as_object_mut() {
                            object.insert("unit".into(), json!(unit));
                        } else {
                            body = json!({ "unit": unit });
                        }
                    }
                    let (reply, answer) = channel();
                    let path = path.to_owned();
                    let _ = queue.send(Msg::Api { path, body, reply });
                    match answer.recv_timeout(Duration::from_secs(20)) {
                        Ok(r) => r.map_err(|e| (400, e)),
                        Err(_) => Err((500, "daemon is busy or stopping".into())),
                    }
                }
                Err(e) => Err((400, e)),
            }
        }
        Some(_) if unit.is_some() && *req.method() == Method::Post => {
            Err((403, "not allowed from a unit".to_owned()))
        }
        _ if !authorised => Err((403, "bad token".to_owned())),
        _ => Err((404, "not found".to_owned())),
    };
    let (status, body) = match result {
        Ok(v) => (200, v),
        Err((s, e)) => (s, json!({ "error": e })),
    };
    respond_json(req, status, body);
}

/// The scope's battlefronts, for the canvas only: h1 runs nothing from it.
fn fronts(scope: &std::path::Path) -> Value {
    std::fs::read(scope.join("h1.fronts.json"))
        .ok()
        .filter(|bytes| bytes.len() <= 256 * 1024)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]))
}

/// The desktop theme's colours (Omarchy), so the canvas matches the system.
fn theme() -> Value {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")));
    let text = state
        .and_then(|d| std::fs::read_to_string(d.join("omarchy/current/theme/colors.toml")).ok());
    let colours: serde_json::Map<String, Value> = text
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| {
            let value = value.trim().trim_matches('"');
            (value.starts_with('#') && value.len() == 7)
                .then(|| (name.trim().to_string(), json!(value)))
        })
        .collect();
    Value::Object(colours)
}

/// Move a finished run's unit folders to the log store's pending folder.
fn retire_units(scope: &std::path::Path, secrets: &[String]) -> Result<(), String> {
    let state = scope::state_dir(scope);
    let name = state
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "scope".into());
    crate::logs::retire(&state.join("units"), &name, secrets)
}

fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let tmp = path.with_extension("tmp");
    std::io::Write::write_all(&mut options.open(&tmp)?, text.as_bytes())?;
    std::fs::rename(tmp, path)
}

/// Run the daemon for `scope` until `down` or a termination signal.
pub fn serve(scope: PathBuf) -> Result<(), String> {
    raise_file_limit();
    let state = scope::state_dir(&scope);
    std::fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let lock = std::fs::File::create(state.join("daemon.lock")).map_err(|e| e.to_string())?;
    // A daemon that was just told to stop holds this until its run is put away.
    let waited = Instant::now() + Duration::from_secs(8);
    while lock.try_lock().is_err() {
        if Instant::now() > waited {
            return Err("a daemon already serves this scope".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::spawn(crate::logs::pack_pending);
    #[cfg(unix)]
    unsafe {
        let handler = on_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let server = Server::http("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = server.server_addr().to_ip().ok_or("no address")?.port();
    let endpoint = Arc::new(crate::endpoint::Endpoint::new(port)?);
    let mut random = [0u8; 24];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let token: String = random.iter().map(|b| format!("{b:02x}")).collect();

    // Bounded: a program that floods its terminal waits for the daemon, instead
    // of filling its memory and putting everyone's keys behind the backlog.
    let (queue, inbox) = sync_channel(QUEUE);
    let sink = queue.clone();
    let mux = Mux::new(Arc::new(move |m| {
        let _ = sink.send(Msg::Mux(m));
    }));
    // The outbox first: numbering and the ring resume from disk, and every
    // event from here on, recover's included, is written through it.
    let events = state.join("events");
    let hidden_bus = mux.bus.clone();
    let (outbox, recovered) =
        crate::outbox::Outbox::start(&events, Box::new(move || hidden_bus.hidden()))
            .map_err(|e| e.to_string())?;
    mux.bus.resume_from(recovered.last, recovered.events);
    mux.bus.attach(outbox.sender());
    let (acp, acp_inbox) = std::sync::mpsc::channel::<(String, crate::acp::Out)>();
    {
        let queue = queue.clone();
        std::thread::spawn(move || {
            while let Ok((owner, out)) = acp_inbox.recv() {
                if queue.send(Msg::Acp(owner, out)).is_err() {
                    break;
                }
            }
        });
    }
    let mut daemon = Daemon {
        scope: scope.clone(),
        mux,
        queue: queue.clone(),
        run: None,
        endpoint: endpoint.clone(),
        stopping: None,
        remembered: recovered.state.clone().unwrap_or_default(),
        carried: None,
        stuck: None,
        resumed: false,
        kept: false,
        stop_secrets: Vec::new(),
        outbox: outbox.sender(),
        acp,
        recall: Arc::new(std::sync::Mutex::new(None)),
        indexer: None,
        made: None,
        indexing: Arc::default(),
        quiet: Instant::now(),
    };
    daemon.mux.bus.hide(daemon.secrets());
    for aside in &recovered.aside {
        let detail = format!("set a damaged record aside as {}", aside.display());
        daemon.mux.event("record", "", detail);
    }
    daemon.recover(recovered.state);
    daemon.mux.bus.hide(daemon.secrets());
    let bus = daemon.mux.bus.clone();
    {
        let endpoint = endpoint.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(30));
                if let Some(pool) = endpoint.pool() {
                    pool.close_idle();
                }
            }
        });
    }
    {
        let token = token.clone();
        let endpoint = endpoint.clone();
        let recall = daemon.recall.clone();
        std::thread::spawn(move || {
            for req in server.incoming_requests() {
                let (token, queue, bus, endpoint, events, recall) = (
                    token.clone(),
                    queue.clone(),
                    bus.clone(),
                    endpoint.clone(),
                    events.clone(),
                    recall.clone(),
                );
                std::thread::spawn(move || {
                    OPEN.fetch_add(1, Ordering::SeqCst);
                    ASKED.store(true, Ordering::SeqCst);
                    answer(req, &token, &queue, &bus, &endpoint, &events, &recall);
                    OPEN.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
    }
    let info = Info {
        port,
        token,
        pid: std::process::id(),
        scope,
    };
    let file = info_file(&state);
    let body = serde_json::to_string(&info).map_err(|e| e.to_string())?;
    write_private(&file, &body).map_err(|e| e.to_string())?;
    let (scope, secrets, kept) = daemon.run(inbox);
    outbox.close();
    // A kept run's unit folders stay where a resume looks for them.
    if !kept && let Err(e) = retire_units(&scope, &secrets) {
        eprintln!("h1 logs: {e}");
    }
    let _ = std::fs::remove_file(file);
    drop(lock);
    crate::logs::pack_pending();
    Ok(())
}
