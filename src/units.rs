//! Layer 5, agent spawn: units take house slots, work, and are replaced until
//! their production is done.

use crate::bp;
use crate::context::{self, Notes};
use crate::engine::{self, Call, Houses, Limits, Seen, Slot, Verdict};
use crate::health;
use crate::mux::{Mux, SpawnSpec, Tag};
use crate::plan::{Agent, Check, Kind, MAX_UNITS, Plan};
use crate::services::Services;
use crate::signin;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Reviews that may object to one unit before it counts as failed.
const MAX_REVIEWS: u32 = 3;

const DONE_EVERY: Duration = Duration::from_secs(2);
const HEALTH_EVERY: Duration = Duration::from_secs(5);
/// Extra lives for deaths that were the provider's fault.
/// Provider failures a unit outlives before it is given up: about an hour of outage.
const HOUSE_DEATHS: u32 = 30;
/// Seconds from the daemon's environment, so a live run can prove a rule quickly.
fn secs(name: &str, or: Duration) -> Duration {
    let set = std::env::var(name).ok().and_then(|v| v.parse().ok());
    set.map_or(or, Duration::from_secs)
}

/// Local wall-clock seconds since midnight, for reset clock times.
fn local_secs_of_day() -> u64 {
    #[cfg(unix)]
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&t, &mut tm).is_null() {
            return (tm.tm_hour * 3600 + tm.tm_min * 60 + tm.tm_sec) as u64;
        }
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() % 86_400)
}

/// Free space a new spawn needs on the scope and unit filesystems.
/// `H1_MIN_FREE_MB` overrides it; 0 turns the guard off.
fn min_free_mb() -> u64 {
    std::env::var("H1_MIN_FREE_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500)
}

/// Bytes free for an unprivileged writer on `path`'s filesystem,
/// looking at the nearest ancestor that exists.
#[cfg(unix)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    for at in path.ancestors() {
        let Ok(c) = std::ffi::CString::new(at.as_os_str().as_bytes()) else {
            continue;
        };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0 {
            return Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64));
        }
    }
    None
}

#[cfg(not(unix))]
fn free_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Replace a unit that never starts working, when no observer sets the time.
const SPAWN_MS: u64 = 180_000;
/// Screen text of a question h1 must not answer, lower case. Wordings are
/// the ones Claude Code, Codex and the Gemini/Antigravity CLI (agy) ship;
/// longest first so the reported phrase is the specific one.
const PROMPTS: [&str; 18] = [
    "quick safety check: is this a project you created or one you trust",
    "do you trust the contents of this directory",
    "do you trust the files in this folder",
    "would you like to run the following command",
    "would you like to make the following edits",
    "would you like to grant these permissions",
    "do you want to make this edit",
    "add and trust this folder",
    "do you want to proceed",
    "allow calling this tool",
    "trust this repository",
    "bypass permissions mode",
    "allow execution of",
    "allow this command",
    "trust this folder",
    "run this command?",
    "enable full access",
    "do you trust",
];

/// A line with box borders and selection markers removed. A leading `>`
/// is kept: on a screen that is a markdown quote, not a dialog.
fn bare(line: &str) -> &str {
    line.trim_start_matches([
        ' ', '\u{2502}', '|', '\u{276f}', '\u{203a}', '\u{2022}', '\u{25cf}', '\u{25cb}', '-', '*',
    ])
    .trim_start()
}

/// An answer line of a dialog: `Some(true)` for the yes side, `Some(false)`
/// for the no side. Numbering and a selection marker may precede it.
fn answer(line: &str) -> Option<bool> {
    if line.starts_with("    ") || line.trim_start().starts_with('>') {
        return None; // indented code or a quote, not a dialog
    }
    let mut text = bare(line);
    if let Some(rest) = text.strip_prefix(|c: char| c.is_ascii_digit()) {
        text = rest.trim_start_matches(['.', ')', ' ']);
    }
    if text.len() > 120 {
        return None;
    }
    let starts = |words: &[&str]| {
        words.iter().any(|w| {
            text.strip_prefix(w)
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphabetic()))
        })
    };
    if starts(&[
        "don't trust",
        "do not trust",
        "no",
        "deny",
        "exit",
        "quit",
        "cancel",
        "go back",
    ]) {
        Some(false)
    } else if starts(&[
        "yes",
        "allow",
        "trust folder",
        "trust parent",
        "accept",
        "proceed",
        "apply full access",
    ]) {
        Some(true)
    } else {
        None
    }
}

fn footer(line: &str) -> bool {
    [
        "esc to cancel",
        "enter to confirm",
        "enter to submit",
        "enter to select",
        "press enter",
        "use arrows",
        "tab to amend",
    ]
    .iter()
    .any(|f| line.contains(f))
}

/// A box border or separator row: nothing but box-drawing characters.
fn rule(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty()
        && t.chars()
            .all(|c| c == ' ' || ('\u{2500}'..='\u{257f}').contains(&c))
}

/// The last 12 non-empty lines of a screen, newest first.
fn screen_tail(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .collect();
    let mut tail = lines
        .iter()
        .take(12)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    // A fence opened above the window is still open where the window starts.
    let above = lines.iter().skip(12);
    if above.filter(|l| l.trim_start().starts_with("```")).count() % 2 == 1 {
        tail.push_str("\n```"); // newest first, so this is the oldest line
    }
    tail
}

/// The owner prompt a screen tail is held at, if any. `tail` is the last
/// non-empty screen lines, newest first, lower case. A phrase alone is
/// not a prompt: a unit quoting one in prose, code or grep output must
/// not be held. A real dialog has the question at the start of a line
/// with answer lines (or a key hint) below it, at the bottom of the
/// screen, and nothing but answers and hints after them. h1 never
/// answers; this only names what the unit is waiting on.
fn owner_prompt(tail: &str) -> Option<&'static str> {
    let lines: Vec<&str> = tail.lines().rev().collect();
    // Lines inside a fenced block are quoted output.
    let mut fenced = vec![false; lines.len()];
    let mut inside = false;
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("```") {
            inside = !inside;
            fenced[i] = true;
        } else {
            fenced[i] = inside;
        }
    }
    let settled = |from: usize| {
        // After the last answer, only answers and key hints may follow.
        let last = (from..lines.len())
            .rev()
            .find(|&i| answer(lines[i]).is_some());
        match last {
            Some(last) => lines[last + 1..]
                .iter()
                .all(|l| rule(l) || footer(l) || answer(l).is_some()),
            None => false,
        }
    };
    for (i, line) in lines.iter().enumerate() {
        if fenced[i] || line.starts_with("    ") {
            continue;
        }
        let text = bare(line);
        if text.starts_with(['>', '`', '"', '\'', '#']) {
            continue;
        }
        let Some(phrase) = PROMPTS.into_iter().find(|p| {
            text.find(p).is_some_and(|at| {
                // At the start of the line, not mid-sentence; the bypass
                // warning names the mode after a prefix, so it is exempt.
                (at <= 8 && !text[..at].chars().any(char::is_alphabetic))
                    || *p == "bypass permissions mode"
            })
        }) else {
            continue;
        };
        let below = &lines[i + 1..(i + 9).min(lines.len())];
        let answered = below.iter().any(|l| answer(l).is_some());
        let hinted = below.iter().any(|l| footer(l));
        if (answered && settled(i + 1))
            || (hinted && below.iter().filter(|l| !rule(l)).count() <= 3)
        {
            return Some(phrase);
        }
    }
    // Some dialogs show only the command and its answers, with no
    // question wording to match. A known yes/no answer pair at the
    // bottom of the screen is still an owner prompt.
    let known = |line: &str| {
        let text = bare(line);
        let text = match text.strip_prefix(|c: char| c.is_ascii_digit()) {
            Some(rest) => rest.trim_start_matches(['.', ')', ' ']),
            None => text,
        };
        [
            "yes, allow",
            "yes, i trust",
            "yes, i accept",
            "yes, proceed",
            "yes, continue",
            "yes, auto-accept",
            "no, exit",
            "no, quit",
            "no, deny",
            "don't trust",
            "go back",
        ]
        .iter()
        .any(|k| text.starts_with(k))
    };
    for i in 0..lines.len() {
        if fenced[i] || !known(lines[i]) {
            continue;
        }
        let pair = (i + 1..(i + 5).min(lines.len())).any(|j| {
            known(lines[j])
                && answer(lines[i]).is_some()
                && answer(lines[j]).is_some()
                && answer(lines[i]) != answer(lines[j])
        });
        if pair && settled(i) {
            return Some("permission prompt");
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Beyond the production's queue cap; admitted as slots free.
    Queued,
    Waiting,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Unit {
    pub name: String,
    pub production: String,
    pub index: u32,
    pub state: State,
    pub house: String,
    pub attempt: u32,
    pub pane: Option<u64>,
    pub tokens: Option<u64>,
    pub note: String,
    pub doing: String,
    /// Why the previous attempt was lost; `note` gets overwritten by waits.
    #[serde(skip)]
    lost: String,
    /// For a review unit: the unit it judges. Empty for every other unit.
    #[serde(skip)]
    review_of: String,
    /// This review unit's answer has been acted on.
    #[serde(skip)]
    judged: bool,
    /// Times a review sent this unit back.
    #[serde(skip)]
    reviews: u32,
    /// What the last review said was wrong.
    #[serde(skip)]
    objection: String,
    #[serde(skip)]
    said: String,
    #[serde(skip)]
    trouble: Option<String>,
    #[serde(skip)]
    reported: bool,
    /// When the unit last reported anything.
    #[serde(skip)]
    heard: Instant,
    /// The house this unit last went quiet in.
    #[serde(skip)]
    stalled_in: Option<String>,
    /// Tool calls started and not yet ended.
    #[serde(skip)]
    tools: std::collections::BTreeSet<String>,
    #[serde(skip)]
    at: usize,
    #[serde(skip)]
    house_deaths: u32,
    /// Attempts ended by a named provider limit; nobody's failure.
    #[serde(skip)]
    limit_deaths: u32,
    #[serde(skip)]
    compacted: bool,
    /// When the unit last said it was done, until a check has answered.
    #[serde(skip)]
    claimed: Option<Instant>,
    /// The done check passed, or the unit said so and there is no check.
    #[serde(skip)]
    done: bool,
    /// Checked before the first spawn.
    #[serde(skip)]
    checked: bool,
    #[serde(skip)]
    redo: bool,
    #[serde(skip)]
    probing: bool,
    /// The check was run once more after the process left.
    #[serde(skip)]
    last_look: bool,
    #[serde(skip)]
    next_done: Instant,
    #[serde(skip)]
    asked_done: Instant,
    #[serde(skip)]
    next_health: Instant,
    /// Recent finished calls as (hash, tool), oldest first; hash only.
    #[serde(skip)]
    calls: Vec<(String, String)>,
    /// Tool calls that were running when h1 died; outcome unknown.
    #[serde(skip)]
    unsure: Vec<String>,
    /// Key values copied into this unit's private sign-in folder.
    #[serde(skip)]
    signin_keys: Vec<String>,
    /// Answers "spawn more?" for its line; not a worker.
    #[serde(skip)]
    decision: bool,
    #[serde(skip)]
    watch: bool,
    /// The text of the job file this unit was made from, else empty.
    pub job: String,
}

/// A check to run off the daemon thread.
pub enum Job {
    Done {
        unit: usize,
        check: Check,
        cwd: PathBuf,
        secrets: Vec<String>,
    },
    House {
        name: String,
        check: Check,
        secrets: Vec<String>,
    },
}

pub struct Finished {
    pub label: String,
    pub dir: PathBuf,
    pub said: String,
}

pub struct Units {
    pub versions: Option<crate::versions::Writer>,
    pub list: Vec<Unit>,
    pub finished: Vec<Finished>,
    pub endpoint: Option<std::sync::Arc<crate::endpoint::Endpoint>>,
    pub agents: Option<crate::agents::Agents>,
    pub houses: Houses,
    pub kia: u32,
    /// Where each unit keeps its session.
    dir: PathBuf,
    house_probes: Vec<(String, Instant, bool)>,
    next_spawn: Instant,
    complete: bool,
    /// Productions whose decide line may still add a worker.
    asking: Vec<usize>,
    watching: bool,
    pub met: Option<bool>,
    pub round: u32,
    pub checks: Vec<serde_json::Value>,
    validated: bool,
    has_validate: bool,
    /// The plan has a `jobs` production, so the run never finishes.
    endless: bool,
    jobs_next: Instant,
    /// Names won before a restart, for job files read again after it.
    done_before: std::collections::BTreeSet<String>,
    jobs_skipped: std::collections::BTreeSet<String>,
    tries: u32,
    objection: String,
    /// Free MB a spawn needs; see `min_free_mb`.
    pub min_free_mb: u64,
    /// The low-disk event for this episode has been logged.
    disk_low: bool,
}

/// How a unit with a shell keeps a note.
const NOTE_HOW: &str = "run `h1 note \"what is done, what is next\"`";

fn is_pi(argv: &[String]) -> bool {
    argv.first()
        .and_then(|p| Path::new(p).file_name())
        .is_some_and(|n| n == "pi")
}

/// Start the program with nothing of its own loaded: no skills, context
/// files, extensions or tool servers but what H1 hands it. Only programs
/// whose switches are known are changed. Nothing on disk is touched.
fn strip(argv: &mut Vec<String>, tools: bool) {
    let program = argv
        .first()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_owned();
    let mut add = |long: &str, short: &str| {
        if !argv.iter().any(|a| a == long || a == short) {
            argv.push(long.into());
        }
    };
    match program.as_str() {
        "pi" => {
            add("--no-extensions", "-ne");
            add("--no-skills", "-ns");
            add("--no-prompt-templates", "-np");
            add("--no-context-files", "-nc");
            add("--no-approve", "-na");
            // Even with tools: h1's own extension calls the granted servers.
            add("--no-mcp", "--no-mcp");
        }
        // With tools, H1 adds this itself along with their list.
        "claude" if !tools => add("--strict-mcp-config", "--strict-mcp-config"),
        "codex" if argv.get(1).is_some_and(|a| a == "exec") => {
            for flag in ["--ignore-rules", "--ignore-user-config"] {
                if !argv.iter().any(|a| a == flag) {
                    argv.insert(2, flag.into());
                }
            }
        }
        _ => {}
    }
}

/// Add `permission: ask` to the config OpenCode reads from its environment,
/// unless the plan's own content already sets `permission`.
fn ask_first(env: &mut crate::env::Vars) -> Result<(), String> {
    const NAME: &str = "OPENCODE_CONFIG_CONTENT";
    let text = env.get(NAME).map_or("{}", String::as_str);
    let mut config: serde_json::Map<String, Value> =
        serde_json::from_str(text).map_err(|e| format!("{NAME} is not a JSON object: {e}"))?;
    config.entry("permission").or_insert_with(|| "ask".into());
    env.insert(NAME.into(), Value::Object(config).to_string());
    Ok(())
}

fn agent(plan: &Plan, at: usize) -> Option<&Agent> {
    match &plan.productions[at].kind {
        Kind::Agent(a) => Some(a),
        Kind::Service(_) => None,
    }
}

fn first_line(plan: &Plan) -> Option<usize> {
    (0..plan.productions.len()).find(|&at| agent(plan, at).is_some())
}

/// Private sign-in folders live beside the sessions folder, never in it:
/// that one is packed into the log store.
fn signin_root(dir: &Path) -> PathBuf {
    dir.parent()
        .map_or_else(|| dir.to_owned(), Path::to_owned)
        .join("signin")
}

impl Drop for Units {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(signin_root(&self.dir));
    }
}

fn blank_unit(name: String, production: String, index: u32, at: usize, checked: bool) -> Unit {
    let now = Instant::now();
    Unit {
        name,
        production,
        index,
        state: State::Waiting,
        house: String::new(),
        attempt: 0,
        pane: None,
        tokens: None,
        lost: String::new(),
        note: String::new(),
        doing: String::new(),
        said: String::new(),
        trouble: None,
        reported: false,
        heard: Instant::now(),
        tools: Default::default(),
        stalled_in: None,
        at,
        house_deaths: 0,
        limit_deaths: 0,
        compacted: false,
        claimed: None,
        done: false,
        checked,
        redo: false,
        probing: false,
        last_look: false,
        next_done: now,
        asked_done: now,
        next_health: now,
        calls: Vec::new(),
        unsure: Vec::new(),
        signin_keys: Vec::new(),
        decision: false,
        watch: false,
        review_of: String::new(),
        judged: false,
        reviews: 0,
        objection: String::new(),
        job: String::new(),
    }
}

/// The `*.md` files of a jobs folder as (stem, path), in name order.
fn job_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|x| x == "md") && path.is_file())
        // A file still being written is read on a later look.
        .filter(|path| {
            let age = path.metadata().and_then(|m| m.modified()).ok();
            age.and_then(|t| t.elapsed().ok())
                .is_none_or(|age| age >= Duration::from_secs(1))
        })
        .filter_map(|path| Some((path.file_stem()?.to_str()?.to_owned(), path)))
        .collect();
    found.sort();
    found
}

/// A job file's stem becomes part of a unit name, a folder and a ref.
fn safe_stem(stem: &str) -> bool {
    stem.starts_with(|c: char| c.is_ascii_alphanumeric())
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn first_units(plan: &Plan) -> Vec<Unit> {
    let mut list = Vec::new();
    for (at, p) in plan.productions.iter().enumerate() {
        let Some(a) = agent(plan, at) else { continue };
        for index in 1..=a.units {
            let mut unit = blank_unit(
                format!("{}-{index}", p.name),
                p.name.clone(),
                index,
                at,
                a.done.is_none(),
            );
            if index > a.queue {
                unit.state = State::Queued;
            }
            list.push(unit);
        }
    }
    list
}

fn asking_lines(plan: &Plan) -> Vec<usize> {
    (0..plan.productions.len())
        .filter(|&at| agent(plan, at).is_some_and(|a| a.decide.is_some()))
        .collect()
}

impl Units {
    pub fn new(plan: &Plan, dir: PathBuf) -> Units {
        let now = Instant::now();
        let list = first_units(plan);
        // Left over from a killed daemon: copied keys must not linger.
        let _ = std::fs::remove_dir_all(signin_root(&dir));
        let houses = plan
            .houses
            .iter()
            .map(|h| Slot {
                name: h.name.clone(),
                slots: h.slots,
                busy: 0,
                down_until: None,
                failures: 0,
                ready: h.probe.is_none(),
            })
            .collect();
        let asking = asking_lines(plan);
        Units {
            list,
            finished: Vec::new(),
            endpoint: None,
            agents: None,
            houses: Houses(houses),
            kia: 0,
            dir,
            house_probes: Vec::new(),
            next_spawn: now,
            complete: false,
            asking,
            watching: plan.observer.is_some(),
            met: None,
            round: 1,
            checks: Vec::new(),
            validated: plan.observer.as_ref().is_none_or(|o| o.validate.is_none()),
            has_validate: plan.observer.as_ref().is_some_and(|o| o.validate.is_some()),
            endless: (0..plan.productions.len())
                .any(|at| agent(plan, at).is_some_and(|a| a.jobs.is_some())),
            jobs_next: now,
            done_before: Default::default(),
            jobs_skipped: Default::default(),
            tries: 0,
            objection: String::new(),
            min_free_mb: min_free_mb(),
            disk_low: false,
            versions: None,
        }
    }

    /// Record tool calls left unsure by a dead daemon on their units.
    pub fn unsure(&mut self, calls: &[(String, u64, String)]) {
        for (name, _, tool) in calls {
            if let Some(u) = self.list.iter_mut().find(|u| &u.name == name) {
                u.unsure.push(tool.clone());
            }
        }
    }

    /// Key values copied into running units' private sign-in folders.
    pub fn held(&self) -> Vec<String> {
        self.list
            .iter()
            .flat_map(|u| u.signin_keys.iter())
            // A local server's dummy key ("none", "ollama") is no secret, and
            // masking it would blank that word everywhere.
            .filter(|k| k.len() >= 8 && !k.starts_with('!'))
            .cloned()
            .collect()
    }

    pub fn done_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .list
            .iter()
            .filter(|u| u.state == State::Done && u.review_of.is_empty())
            .filter(|u| !self.list.iter().any(|r| r.review_of == u.name && !r.judged))
            .map(|u| u.name.clone())
            .collect();
        // A review still running when the daemon dies is asked again on resume:
        // the worker stays out of the done names above, and this marker
        // carries the pending review and its send-back count instead.
        for r in self
            .list
            .iter()
            .filter(|u| !u.review_of.is_empty() && !u.judged)
        {
            let reviews = self
                .list
                .iter()
                .find(|u| u.name == r.review_of)
                .map_or(0, |u| u.reviews);
            names.push(format!(
                "@review:{}:{}:{}:{}",
                r.at, r.production, r.name, reviews
            ));
        }
        // A done job whose file was gone at this restart has no unit in
        // the list, but its name must survive to the next restart too:
        // the file put back later is still the same finished job. Only for
        // such plans: an observer's next round reuses unit names, and those
        // are new work.
        if self.endless {
            for name in &self.done_before {
                if !name.starts_with('@') && !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
        if self.round > 1 {
            names.push(format!("@round-{}", self.round));
        }
        if self.validated && self.has_validate {
            names.push("@validated".into());
        }
        names
    }

    /// A unit says what it is doing; only a change is worth an event.
    pub fn report(&mut self, mux: &mut Mux, body: &Value) {
        let Some(name) = body["unit"].as_str() else {
            return;
        };
        let Some(u) = self
            .list
            .iter_mut()
            .find(|u| u.name == name && u.state == State::Running)
        else {
            return;
        };
        u.heard = Instant::now();
        let kind = body["kind"].as_str().unwrap_or_default();
        // One short line at most: an error's full text stays off the bus.
        let line = body["text"].as_str().unwrap_or_default().lines().next();
        let text: String = line.unwrap_or_default().chars().take(120).collect();
        let (changed, detail) = match kind {
            "working" => (
                std::mem::replace(&mut u.doing, kind.into()) != kind,
                String::new(),
            ),
            "idle" => {
                u.tools.clear();
                if let Some(w) = &self.versions {
                    w.snapshot(
                        crate::versions::Who::new(&u.name, u.attempt),
                        crate::versions::Paths::All,
                        "turn",
                    );
                }
                let doing = if text.is_empty() {
                    kind.into()
                } else {
                    format!("idle: {text}")
                };
                (
                    std::mem::replace(&mut u.doing, doing.clone()) != doing,
                    text,
                )
            }
            "tokens" => match body["tokens"].as_u64() {
                Some(n) => {
                    let changed = u.tokens != Some(n) || !u.reported;
                    u.tokens = Some(n);
                    u.reported = true;
                    (changed, n.to_string())
                }
                None => return,
            },
            "trouble" => {
                let changed = u.trouble.as_deref() != Some(&text) || u.doing != kind;
                u.trouble = Some(text.clone());
                u.doing = kind.into();
                (changed, text)
            }
            "compacted" => (true, text),
            "tool" => {
                // ACP units report no separate working or tokens; a running
                // tool is working and reporting, so the tool limit runs
                // during it and the hang clock runs once it ends.
                u.doing = "working".into();
                u.reported = true;
                if !text.is_empty() {
                    u.tools.insert(text);
                }
                (false, String::new())
            }
            "tool_done" => {
                u.tools.remove(&text);
                // Each action that changed files gets its own version. Only
                // the tool's name is taken: never its arguments or result.
                let tool: String = body["tool"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(40)
                    .collect();
                if !matches!(tool.as_str(), "read" | "grep" | "find" | "ls")
                    && let Some(w) = &self.versions
                {
                    let why = format!("tool {tool}");
                    w.snapshot(
                        crate::versions::Who::new(&u.name, u.attempt),
                        crate::versions::Paths::All,
                        why.trim_end(),
                    );
                }
                (false, String::new())
            }
            "call" => {
                let (Some(hash), Some(tool)) = (body["hash"].as_str(), body["tool"].as_str())
                else {
                    return;
                };
                if hash.is_empty() || tool.is_empty() {
                    return;
                }
                let hash: String = hash.chars().take(128).collect();
                let tool: String = tool.chars().take(64).collect();
                u.calls.push((hash, tool));
                if u.calls.len() > 1024 {
                    u.calls.drain(..u.calls.len() - 1024);
                }
                (false, String::new())
            }
            _ => return,
        };
        if changed {
            mux.event(kind, &u.name, detail);
        }
    }

    /// Units already won before the daemon was restarted. A decide
    /// line's added workers and ask units are rebuilt from their
    /// names, so the count survives the restart.
    pub fn restore(&mut self, done: &[String]) {
        self.done_before = done.iter().cloned().collect();
        for name in done {
            if let Some(round) = name
                .strip_prefix("@round-")
                .and_then(|n| n.parse::<u32>().ok())
            {
                self.round = round;
            }
            if name == "@validated" {
                self.validated = true;
            }
        }
        // A review that was running when the daemon died: the worker is done and
        // only its review is asked again, in a fresh session.
        for name in done {
            let Some(rest) = name.strip_prefix("@review:") else {
                continue;
            };
            let mut parts = rest.splitn(4, ':');
            let (Some(at), Some(production), Some(review), Some(reviews)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(at) = at.parse::<usize>() else {
                continue;
            };
            let Some((worker, n)) = review.rsplit_once("-review-") else {
                continue;
            };
            let Ok(n) = n.parse::<u32>() else {
                continue;
            };
            if self.list.iter().any(|u| u.name == review) {
                continue;
            }
            if let Some(u) = self.list.iter_mut().find(|u| u.name == worker) {
                u.state = State::Done;
                u.note = "done before the restart".into();
                u.reviews = reviews.parse().unwrap_or(0);
            } else {
                let index = 1 + self.list.iter().filter(|u| u.at == at).count() as u32;
                let mut unit = blank_unit(worker.into(), production.into(), index, at, true);
                unit.state = State::Done;
                unit.note = "done before the restart".into();
                unit.reviews = reviews.parse().unwrap_or(0);
                self.list.push(unit);
            }
            let _ = std::fs::remove_file(self.dir.join(format!("{review}.answer")));
            let mut unit = blank_unit(review.into(), production.into(), n, at, true);
            unit.decision = true;
            unit.review_of = worker.into();
            self.list.push(unit);
        }
        for name in done {
            if self.list.iter().any(|u| &u.name == name) {
                continue;
            }
            let mut best: Option<(String, usize, bool, u32)> = None;
            for u in self.list.iter().filter(|u| !u.decision) {
                let Some(suffix) = name
                    .strip_prefix(&u.production)
                    .and_then(|s| s.strip_prefix('-'))
                else {
                    continue;
                };
                let (decision, digits) = match suffix.strip_prefix("ask-") {
                    Some(d) => (true, d),
                    None => (false, suffix),
                };
                let Ok(index) = digits.parse::<u32>() else {
                    continue;
                };
                if index == 0 {
                    continue;
                }
                if best.as_ref().is_none_or(|b| u.production.len() > b.0.len()) {
                    best = Some((u.production.clone(), u.at, decision, index));
                }
            }
            if let Some((prod, at, decision, index)) = best {
                let mut unit = blank_unit(name.clone(), prod, index, at, true);
                unit.decision = decision;
                unit.state = State::Done;
                unit.note = "done before the restart".into();
                self.list.push(unit);
            }
        }
        for u in self.list.iter_mut().filter(|u| done.contains(&u.name)) {
            u.state = State::Done;
            u.note = "done before the restart".into();
        }
        let observer = format!("observer-ask-{}", self.round);
        if done.iter().any(|n| n == &observer) {
            self.met = Some(self.said_yes(&observer));
            self.watching = false;
        }
    }

    /// Make a unit for each new file of every `jobs` folder, looking at
    /// most every two seconds. A file changed or removed later changes
    /// nothing already taken.
    fn take_jobs(&mut self, plan: &Plan, mux: &mut Mux) {
        let now = Instant::now();
        if !self.endless || now < self.jobs_next {
            return;
        }
        self.jobs_next = now + Duration::from_secs(2);
        for (at, p) in plan.productions.iter().enumerate() {
            let Some(a) = agent(plan, at) else { continue };
            let Some(dir) = &a.jobs else { continue };
            for (stem, path) in job_files(dir) {
                let name = format!("{}-{stem}", p.name);
                if let Some(u) = self.list.iter_mut().find(|u| u.at == at && u.name == name) {
                    // A job unit rebuilt at restart (its review was still
                    // running) has no brief text until the file is read.
                    if u.job.is_empty()
                        && let Ok(text) = std::fs::read_to_string(&path)
                    {
                        u.job = text;
                    }
                    continue;
                }
                let why = if !safe_stem(&stem) {
                    Some("name it with letters, digits, - or _")
                } else if self.list.iter().any(|u| u.name == name) {
                    Some("a unit already has that name")
                } else {
                    None
                };
                if let Some(why) = why {
                    if self.jobs_skipped.insert(name) {
                        let text = format!("skipped {}: {why}", path.display());
                        mux.event("job", &p.name, text);
                    }
                    continue;
                }
                let text = match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        self.jobs_skipped.remove(&name);
                        text
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                        if self.jobs_skipped.insert(name.clone()) {
                            let text = format!("skipped {}: not UTF-8 text", path.display());
                            mux.event("job", &p.name, text);
                        }
                        continue;
                    }
                    Err(_) => continue,
                };
                if text.trim().is_empty() {
                    continue;
                }
                let index = 1 + self.list.iter().filter(|u| u.at == at).count() as u32;
                let mut unit = blank_unit(name, p.name.clone(), index, at, a.done.is_none());
                unit.job = text;
                if self.done_before.contains(&unit.name) {
                    unit.state = State::Done;
                    unit.note = "done before the restart".into();
                } else {
                    unit.state = State::Queued;
                    mux.event("job", &unit.name, format!("taken from {}", path.display()));
                }
                self.list.push(unit);
            }
        }
    }

    pub fn finished(&self) -> bool {
        !self.endless
            && !self.watching
            && self.asking.is_empty()
            && self
                .list
                .iter()
                .all(|u| matches!(u.state, State::Done | State::Failed))
    }

    /// Every unit there was to do is done: nothing is left to look into.
    pub fn all_done(&self) -> bool {
        self.finished() && !self.list.is_empty() && self.list.iter().all(|u| u.state == State::Done)
    }

    /// A production this one waits for that has ended with a failed unit.
    fn failed_dep(&self, plan: &Plan, at: usize) -> Option<String> {
        let dep = plan.productions[at].after.iter().find(|dep| {
            let units = || {
                self.list
                    .iter()
                    .filter(|u| &u.production == *dep && !u.decision)
            };
            let asking = plan
                .productions
                .iter()
                .position(|p| &p.name == *dep)
                .is_some_and(|pos| self.asking.contains(&pos));
            !asking
                && units().any(|u| u.state == State::Failed)
                && units().all(|u| matches!(u.state, State::Done | State::Failed))
        });
        dep.cloned()
    }

    /// First dependency this production still waits for, for its note.
    /// A decide line is in place only once asking has stopped; a
    /// failed ask unit means no, it does not fail the line.
    fn waiting_dep(&self, plan: &Plan, at: usize, services: &Services) -> Option<String> {
        if !self.validated
            && let Some(first) = first_line(plan)
            && plan.productions[at]
                .after
                .contains(&plan.productions[first].name)
        {
            return Some(plan.productions[first].name.clone());
        }
        plan.productions[at]
            .after
            .iter()
            .find(|dep| {
                let dep = *dep;
                if plan
                    .productions
                    .iter()
                    .position(|p| &p.name == dep)
                    .is_some_and(|pos| self.asking.contains(&pos) || self.under_review(pos))
                {
                    return true;
                }
                let mut units = self
                    .list
                    .iter()
                    .filter(|u| &u.production == dep && !u.decision)
                    .peekable();
                if units.peek().is_some() {
                    !units.all(|u| u.state == State::Done)
                } else {
                    !services.is_healthy(dep)
                }
            })
            .cloned()
    }

    fn notes(&self, plan: &Plan, u: &Unit) -> Notes {
        // The done check names the job; a changed brief is still the same one.
        let job = agent(plan, u.at).map_or_else(String::new, |a| match &a.done {
            _ if u.decision => a.brief.clone(),
            Some(Check::File(f)) => f.display().to_string(),
            Some(Check::Cmd(c)) => c.clone(),
            _ => format!("{}{}", a.brief, u.job),
        });
        let state = self.dir.parent().unwrap_or(&self.dir);
        Notes::of(state, &u.name, &job)
    }

    /// `h1 note` from inside a unit: add to the job's notes, or read them.
    pub fn note(&self, plan: &Plan, name: &str, text: &str) -> Result<String, String> {
        let u = self
            .list
            .iter()
            .find(|u| u.name == name && u.state == State::Running)
            .ok_or_else(|| format!("no running unit {name}"))?;
        let notes = self.notes(plan, u);
        if text.trim().is_empty() {
            return Ok(notes.read().trim_end().to_owned());
        }
        let mut text = text.to_owned();
        for value in &plan.secrets {
            text = text.replace(value, "<secret>");
        }
        // The same text already in the notes is not added again. Compare
        // the line as Notes stores it: whitespace folded, capped at 600
        // bytes, behind a "- " marker.
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut end = line.len().min(600);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        if notes
            .read()
            .lines()
            .any(|l| l.strip_prefix("- ") == Some(&line[..end]))
        {
            return Ok("noted".into());
        }
        notes.add(&text)?;
        Ok("noted".into())
    }

    fn brief(&self, plan: &Plan, u: &Unit, a: &Agent, cwd: &Path) -> String {
        let own = |text: &str| {
            bp::expand(text, |name| match name {
                "unit" => Some(u.name.clone()),
                "index" => Some(u.index.to_string()),
                "units" => Some(a.units.to_string()),
                "round" => Some(self.round.to_string()),
                _ => None,
            })
        };
        if u.watch
            && let Some(o) = &plan.observer
        {
            let lines: String = plan
                .productions
                .iter()
                .enumerate()
                .filter_map(|(at, p)| {
                    agent(plan, at).map(|a| format!("{}: {}\n", p.name, own(&a.brief)))
                })
                .collect();
            if u.name.starts_with("observer-validate-") {
                return format!(
                    "{}\n\nThe production lines were:\n{lines}\nIf nothing here would make the plan fail, write the single word no to the file {}/{}.answer. Otherwise write the reasons there. Then run: h1 done",
                    own(o.validate.as_deref().unwrap_or_default()),
                    self.dir.display(),
                    u.name,
                );
            }
            return format!(
                "{}\n\nThe production lines were:\n{lines}\nWrite the single word yes or no to the file {}/{}.answer, then run: h1 done",
                own(&o.question),
                self.dir.display(),
                u.name,
            );
        }
        if let Some(r) = &a.review
            && let Some(w) = self.list.iter().find(|w| w.name == u.review_of)
        {
            // Placeholders mean the unit under review, not the reviewer.
            let its = |text: &str| {
                bp::expand(text, |name| match name {
                    "unit" => Some(w.name.clone()),
                    "index" => Some(w.index.to_string()),
                    "units" => Some(a.units.to_string()),
                    "round" => Some(self.round.to_string()),
                    _ => None,
                })
            };
            let done = match &a.done {
                Some(Check::File(f)) => {
                    format!("the file {} exists", its(&f.display().to_string()))
                }
                Some(Check::Cmd(c)) => format!("`{}` exits 0", its(c)),
                _ => "the objective is complete".into(),
            };
            let job = its(&format!("{}\n\n{}", a.brief, w.job));
            return format!(
                "{}\n\nYou did not do this work. Unit {} says it finished this job:\n\n{}\n\n\
                 Done means: {done}. Work is in: {}\n\
                 `h1 history {}` lists what it did. Run what you need to check it; change nothing.\n\
                 If the job is done and done well, write the single word yes to the file {}/{}.answer. \
                 Otherwise write there what is wrong, plainly, for that unit to fix. Then run: h1 done",
                own(&r.question),
                w.name,
                job.trim(),
                cwd.display(),
                w.name,
                self.dir.display(),
                u.name,
            );
        }
        if u.decision {
            let count = |states: &[State]| {
                self.list
                    .iter()
                    .filter(|w| w.at == u.at && !w.decision && states.contains(&w.state))
                    .count()
            };
            let question = a.decide.as_ref().map_or("", |d| d.question.as_str());
            let mut notes = String::new();
            for w in self.list.iter().filter(|w| w.at == u.at && !w.decision) {
                let left = self.notes(plan, w).read();
                if !left.is_empty() {
                    notes.push_str(&format!("{}:\n{left}", w.name));
                }
            }
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!("\nNotes left by the workers, oldest first:\n{notes}")
            };
            return format!(
                "{}\n\n{}{}\nWorkers: {} queued, {} running, {} done.\nWrite the single word yes or no to the file {}/{}.answer, then run: h1 done",
                own(question),
                own(&a.brief),
                notes,
                count(&[State::Queued, State::Waiting]),
                count(&[State::Running]),
                count(&[State::Done]),
                self.dir.display(),
                u.name,
            );
        }
        let task = match (a.brief.trim().is_empty(), u.job.is_empty()) {
            (_, true) => own(&a.brief),
            (true, false) => own(&u.job),
            (false, false) => format!("{}\n\n{}", own(&a.brief), own(&u.job)),
        };
        let of = if a.jobs.is_some() {
            self.list.iter().filter(|x| x.at == u.at).count() as u32
        } else {
            a.units
        };
        let done = match &a.done {
            Some(Check::File(f)) => format!("the file {} exists", own(&f.display().to_string())),
            Some(Check::Cmd(c)) => format!("`{}` exits 0", own(c)),
            _ => "the objective is complete".into(),
        };
        let mut text = format!(
            "{}\n\n---\nYou are unit {} ({} of {}) in production \"{}\", hosted by h1.\n\
             Scope: {}\nWork in: {}\nDone means: {done}.\n\
             When you have finished, run this in a shell: h1 done\n\
             After each finished step, {NOTE_HOW}. Whoever continues this job may be \
             another program, and will know only what is in the folder and these notes.\n\
             Tools on this host: {}\n\
             For any other command, `h1 tools WORD` searches everything on your PATH by \
             name and by what it does.\n{}",
            task,
            u.name,
            u.index,
            of,
            u.production,
            plan.scope.display(),
            cwd.display(),
            plan.tools,
            plan.briefing
        );
        if plan.embedder.as_ref().is_some_and(|e| e.units) {
            text.push_str(
                "\nWhat earlier units here finished is searchable: `h1 find WORDS...`. \
                 Look there before you redo or undo something.",
            );
        }
        let house = plan.houses.iter().find(|h| h.name == u.house);
        let mut secrets: Vec<&str> = plan.productions[u.at]
            .secrets
            .iter()
            .chain(house.into_iter().flat_map(|h| &h.secrets))
            .map(String::as_str)
            .collect();
        secrets.sort_unstable();
        secrets.dedup();
        if !secrets.is_empty() {
            text.push_str(&format!(
                "\nSecrets set in your environment (use them by name, never print them): {}",
                secrets.join(", ")
            ));
        }
        if house.is_some_and(|h| h.bare) {
            text.push_str(&context::instructions(&crate::scope::home(), cwd));
        }
        let notes = self.notes(plan, u).read();
        if !notes.is_empty() {
            text.push_str(&format!(
                "\nNotes left at this post by agents before you, oldest first:\n{notes}"
            ));
        }
        if u.attempt > 1 {
            text.push_str(&format!(
                "\nA unit at this post before you was lost ({}). Check what is already in the \
                 folder before you redo anything.",
                u.lost
            ));
            if let Some(diff) = self
                .versions
                .as_ref()
                .and_then(|w| w.predecessor_diff(&u.name, u.attempt))
            {
                text.push_str(&format!("\nWhat that unit changed:\n{diff}"));
            }
        }
        if !u.unsure.is_empty() {
            text.push_str(&format!(
                "\nH1 died while these tool calls were running, so nobody knows whether they happened: {}. Check before you do any of them again.",
                u.unsure.join(", ")
            ));
        }
        if !u.objection.is_empty() {
            text.push_str(&format!(
                "\n\nYou said this was done. A fresh session reviewed it and sent it back:\n{}\n\
                 Fix that; do not start over.",
                u.objection
            ));
        }
        if !self.objection.is_empty() && first_line(plan) == Some(u.at) {
            text.push_str(&format!(
                "\n\nThe observer found this would fail the plan, fix it:\n{}",
                self.objection
            ));
        }
        text
    }

    fn spawn(&mut self, plan: &Plan, mux: &mut Mux, i: usize, house: String) {
        let u = &mut self.list[i];
        u.attempt += 1;
        u.compacted = false;
        u.last_look = false;
        u.tokens = None;
        u.doing = String::new();
        u.trouble = None;
        u.reported = false;
        u.heard = Instant::now();
        u.tools.clear();
        u.calls.clear();
        u.house = house.clone();
        // A reused folder must not lend this unit an earlier one's session.
        let dir = self.dir.join(format!("{}.{}", u.name, u.attempt));
        if dir.join("session").exists()
            && let Some(to) = (1..)
                .map(|n| dir.join(format!("session.old{n}")))
                .find(|p| !p.exists())
        {
            let _ = std::fs::rename(dir.join("session"), to);
        }
        let u = &self.list[i];
        let p = &plan.productions[u.at];
        let (Some(a), Some(h)) = (
            agent(plan, u.at),
            plan.houses.iter().find(|h| h.name == house),
        ) else {
            return;
        };
        if !h.acp.is_empty() {
            self.spawn_acp(plan, mux, i, house);
            return;
        }
        let endpoint = self.endpoint.clone().filter(|_| !p.mcp.is_empty());
        if let Some(endpoint) = &endpoint {
            endpoint.drop_unit(&u.name);
        }
        let unit_dir = self.dir.join(format!("{}.{}", u.name, u.attempt));
        let _ = std::fs::create_dir_all(&unit_dir);
        let fill = |text: &str| {
            bp::expand(text, |name| match name {
                "unit" => Some(u.name.clone()),
                "index" => Some(u.index.to_string()),
                "unit_dir" => Some(unit_dir.display().to_string()),
                _ => None,
            })
        };
        let mut argv: Vec<String> = h.run.iter().map(|s| fill(s)).collect();
        let pi = is_pi(&argv);
        if h.bare {
            strip(&mut argv, !p.mcp.is_empty());
        }
        // Without extensions pi loses its own MCP support too, and with it
        // the servers the plan grants.
        if pi
            && !h.bare
            && !p.mcp.is_empty()
            && argv.iter().any(|a| a == "--no-extensions" || a == "-ne")
        {
            argv.extend(["-e".into(), "builtin:mcp".into()]);
        }
        if pi {
            let ext = self.dir.join("pi_unit.ts");
            let _ = std::fs::write(&ext, include_str!("pi_unit.ts"));
            argv.extend(["-e".into(), ext.display().to_string()]);
        }
        if argv
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .is_some_and(|name| name == "codex")
            && let Some(endpoint) = &endpoint
        {
            let url = endpoint.url();
            for name in &p.mcp {
                argv.extend([
                    "-c".into(),
                    format!("mcp_servers.{name}.url=\"{url}/{name}\""),
                    "-c".into(),
                    format!("mcp_servers.{name}.bearer_token_env_var=\"H1_MCP_TOKEN\""),
                ]);
            }
        }
        if argv
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .is_some_and(|name| name == "claude")
            && let Some(endpoint) = &endpoint
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt as _;
            let token = endpoint.token(&u.name, &p.mcp);
            let mut servers = serde_json::Map::new();
            for name in &p.mcp {
                servers.insert(
                    name.clone(),
                    serde_json::json!({
                        "type": "http",
                        "url": format!("{}/{name}", endpoint.url()),
                        "headers": {"Authorization": format!("Bearer {token}")},
                    }),
                );
            }
            let config = serde_json::json!({"mcpServers": servers});
            let path = unit_dir.join("mcp.json");
            let written = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
                .and_then(|mut file| file.write_all(config.to_string().as_bytes()));
            if let Err(e) = written {
                let message = e.to_string();
                self.lose(plan, mux, i, &message, true);
                return;
            }
            argv.extend([
                "--mcp-config".into(),
                path.display().to_string(),
                "--strict-mcp-config".into(),
            ]);
        }
        // `opencode run` joins the background service unless told otherwise, and
        // that service sees none of this unit's environment.
        if argv
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .is_some_and(|name| name == "opencode")
            && argv.get(1).is_some_and(|arg| arg == "run")
            && !argv.iter().any(|a| a == "--standalone" || a == "--server")
        {
            argv.insert(2, "--standalone".into());
        }
        let mut brief = self.brief(plan, u, a, &p.cwd);
        for value in &plan.secrets {
            brief = brief.replace(value, "<secret>");
        }
        let _ = std::fs::write(unit_dir.join("brief"), &brief);
        argv.push(brief);

        let mut env = plan.env_for(p.secrets.iter().chain(&h.secrets));
        env.extend(p.env.clone());
        env.extend(h.env.iter().map(|(k, v)| (k.clone(), fill(v))));
        env.insert("H1_SCOPE".into(), plan.scope.display().to_string());
        env.insert("H1_UNIT".into(), u.name.clone());
        env.insert("H1_PRODUCTION".into(), u.production.clone());
        env.insert("H1_UNIT_DIR".into(), unit_dir.display().to_string());
        env.insert("H1_BARE".into(), u8::from(h.bare).to_string());
        if let Some(endpoint) = &self.endpoint {
            env.insert("H1_UNIT_URL".into(), endpoint.unit_url());
            env.insert("H1_UNIT_TOKEN".into(), endpoint.token(&u.name, &p.mcp));
        }
        if let Some(endpoint) = &endpoint {
            env.insert("H1_MCP_URL".into(), endpoint.url());
            env.insert("H1_MCP".into(), p.mcp.join(","));
            env.insert("H1_MCP_TOKEN".into(), endpoint.token(&u.name, &p.mcp));
        }
        if argv
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .is_some_and(|name| name == "opencode")
            && let Some(endpoint) = &endpoint
        {
            let token = endpoint.token(&u.name, &p.mcp);
            let text = env
                .get("OPENCODE_CONFIG_CONTENT")
                .map_or("{}", String::as_str);
            let Ok(mut config) = serde_json::from_str::<serde_json::Map<String, Value>>(text)
            else {
                let message = "OPENCODE_CONFIG_CONTENT is not a JSON object";
                self.lose(plan, mux, i, message, true);
                return;
            };
            let Some(mcp) = config
                .entry("mcp")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
            else {
                let message = "OPENCODE_CONFIG_CONTENT mcp is not a JSON object";
                self.lose(plan, mux, i, message, true);
                return;
            };
            for name in &p.mcp {
                mcp.insert(
                    name.clone(),
                    serde_json::json!({
                        "type": "remote",
                        "url": format!("{}/{name}", endpoint.url()),
                        "headers": {"Authorization": format!("Bearer {token}")},
                    }),
                );
            }
            env.insert(
                "OPENCODE_CONFIG_CONTENT".into(),
                Value::Object(config).to_string(),
            );
        }
        // A bare unit sees only its house's sign-in, not the user's whole
        // folder. An error here loses the unit, like the config errors above.
        let mut signin_keys = Vec::new();
        if h.bare && h.acp.is_empty() {
            let private = signin_root(&self.dir).join(format!("{}.{}", u.name, u.attempt));
            let session = unit_dir.join("session");
            match signin::make(&argv, &env, &private, &session) {
                Ok(made) => {
                    env.extend(made.env);
                    signin_keys = made.keys;
                }
                Err(e) => {
                    self.lose(plan, mux, i, &e, true);
                    return;
                }
            }
        }
        // So the unit finds `h1 done`.
        if let Ok(exe) = std::env::current_exe()
            && let Some(bin) = exe.parent()
        {
            let path = env.get("PATH").cloned().unwrap_or_default();
            env.insert("PATH".into(), format!("{}:{path}", bin.display()));
        }
        for line in crate::trust::prepare(&Default::default(), &env, &argv, &p.cwd, &plan.scope) {
            mux.event("trust", &u.name, line);
        }
        let spawned = mux.spawn(SpawnSpec {
            name: u.name.clone(),
            argv,
            cwd: p.cwd.clone(),
            env,
            cols: 110,
            rows: 30,
            tag: Tag {
                kind: "agent".into(),
                production: u.production.clone(),
                index: u.index as usize,
                generation: u.attempt,
                house: house.clone(),
            },
        });
        match spawned {
            Ok(id) => {
                let u = &mut self.list[i];
                u.pane = Some(id);
                u.state = State::Running;
                if let Some(w) = &self.versions {
                    // Where this unit began: what `restore` undoes it to.
                    let who = crate::versions::Who::new(&u.name, u.attempt);
                    w.snapshot(who, crate::versions::Paths::All, "start");
                }
                u.note.clear();
                u.signin_keys = signin_keys;
                u.note.clear();
                self.log_check(plan, i, "spawn", true, "");
            }
            Err(e) => self.lose(plan, mux, i, &e, true),
        }
    }

    fn spawn_acp(&mut self, plan: &Plan, mux: &mut Mux, i: usize, house: String) {
        let u = &self.list[i];
        let p = &plan.productions[u.at];
        let (Some(a), Some(h)) = (
            agent(plan, u.at),
            plan.houses.iter().find(|h| h.name == house),
        ) else {
            return;
        };
        let unit_dir = self.dir.join(format!("{}.{}", u.name, u.attempt));
        let _ = std::fs::create_dir_all(&unit_dir);
        let fill = |text: &str| {
            bp::expand(text, |name| match name {
                "unit" => Some(u.name.clone()),
                "index" => Some(u.index.to_string()),
                "unit_dir" => Some(unit_dir.display().to_string()),
                _ => None,
            })
        };
        // One process for many units: only what the house itself lists.
        let mut env = plan.env_for(&h.secrets);
        env.extend(h.env.iter().map(|(k, v)| (k.clone(), fill(v))));
        if let Ok(exe) = std::env::current_exe()
            && let Some(bin) = exe.parent()
        {
            let path = env.get("PATH").cloned().unwrap_or_default();
            env.insert("PATH".into(), format!("{}:{path}", bin.display()));
        }
        // OpenCode asks about nothing unless told to, and the plan can only
        // answer what it is asked.
        let opencode = h
            .acp
            .first()
            .and_then(|p| Path::new(p).file_name())
            .is_some_and(|n| n == "opencode");
        if opencode && let Err(e) = ask_first(&mut env) {
            self.lose(plan, mux, i, &e, true);
            return;
        }
        if h.acp.iter().any(|arg| arg.contains("codex-acp")) {
            env.entry("INITIAL_AGENT_MODE".into())
                .or_insert_with(|| "read-only".into());
        }
        let mut brief = self.brief(plan, u, a, &p.cwd);
        for value in &plan.secrets {
            brief = brief.replace(value, "<secret>");
        }
        let _ = std::fs::write(unit_dir.join("brief"), &brief);
        let brief = brief.replace(
            NOTE_HOW,
            "call the `note` tool of the `h1` server with `text` saying what is done \
             and what is next",
        );
        let brief = brief.replace(
            "run this in a shell: h1 done",
            "call the `done` tool of the `h1` server (where tools are reached through \
             `execute`, run exactly `return await tools.h1.done({})` and nothing else)",
        );
        let mut allow = h.allow.clone();
        allow.push("h1_done".into());
        allow.push("h1_note".into());
        let mcp = match &self.endpoint {
            Some(endpoint) => {
                let servers: Vec<&String> =
                    p.mcp.iter().filter(|name| name.as_str() != "h1").collect();
                let mut names: Vec<String> = servers.iter().map(|name| (*name).clone()).collect();
                names.push("h1".into());
                let token = endpoint.token(&u.name, &names);
                let mut entries = vec![serde_json::json!({
                    "type": "http",
                    "name": "h1",
                    "url": format!("{}/h1", endpoint.url()),
                    "headers": [{
                        "name": "Authorization",
                        "value": format!("Bearer {token}"),
                    }],
                })];
                entries.extend(servers.iter().map(|name| {
                    serde_json::json!({
                        "type": "http",
                        "name": name,
                        "url": format!("{}/{name}", endpoint.url()),
                        "headers": [{
                            "name": "Authorization",
                            "value": format!("Bearer {token}"),
                        }],
                    })
                }));
                entries
            }
            None => Vec::new(),
        };
        if let Some(endpoint) = &self.endpoint {
            endpoint.share(&u.name);
        }
        for line in crate::trust::prepare(&Default::default(), &env, &h.acp, &p.cwd, &plan.scope) {
            mux.event("trust", &u.name, line);
        }
        let spawned = match &mut self.agents {
            Some(agents) => agents.start(
                mux,
                crate::agents::Start {
                    house: &house,
                    argv: &h.acp,
                    sessions: h.sessions,
                    env: &env,
                    root: &plan.scope,
                    unit: &u.name,
                    attempt: u.attempt,
                    cwd: &p.cwd,
                    mcp,
                    brief,
                    allow,
                    tag: Tag {
                        kind: "agent".into(),
                        production: u.production.clone(),
                        index: u.index as usize,
                        generation: u.attempt,
                        house: house.clone(),
                    },
                },
            ),
            None => Err("acp agents are not configured".into()),
        };
        match spawned {
            Ok(pane) => {
                let u = &mut self.list[i];
                u.pane = Some(pane);
                u.state = State::Running;
                if let Some(w) = &self.versions {
                    // Where this unit began: what `restore` undoes it to.
                    let who = crate::versions::Who::new(&u.name, u.attempt);
                    w.snapshot(who, crate::versions::Paths::All, "start");
                }
                u.note.clear();
                self.log_check(plan, i, "spawn", true, "");
            }
            Err(e) => self.lose(plan, mux, i, &e, true),
        }
    }

    fn write_attempt(&self, unit: &Unit, file: &str, text: &str) {
        let dir = self.dir.join(format!("{}.{}", unit.name, unit.attempt));
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::write(dir.join(file), text);
        }
    }

    /// Keep the last screen and the ending in the attempt folder, so a
    /// finished run's logs say how each unit ended.
    fn capture_end(&self, mux: &mut Mux, i: usize, state: &str, why: &str) {
        let unit = &self.list[i];
        let secrets = self.screen_secrets(mux);
        if let Some(id) = unit.pane
            && let Some(pane) = mux.get_mut(id)
        {
            let text = pane.shown_text(&secrets);
            self.write_attempt(unit, "screen.txt", &text);
        }
        self.write_attempt(unit, "end.txt", &format!("{state}: {why}\n"));
    }

    /// Save the screen of every unit still running, before a stop.
    pub fn save_screens(&self, mux: &mut Mux) {
        let secrets = self.screen_secrets(mux);
        for unit in &self.list {
            if unit.state != State::Running {
                continue;
            }
            if let Some(id) = unit.pane
                && let Some(pane) = mux.get_mut(id)
            {
                let text = pane.shown_text(&secrets);
                self.write_attempt(unit, "screen.txt", &text);
            }
        }
    }

    /// What to mask in a screen that is written down.
    fn screen_secrets(&self, mux: &Mux) -> Vec<String> {
        let mut secrets = mux.bus.hidden();
        secrets.extend(self.held());
        secrets
    }

    /// Queue an ended unit's work for the indexer.
    fn finish(&mut self, i: usize) {
        let u = &mut self.list[i];
        let label = format!("{}.{}", u.name, u.attempt);
        if let Some(w) = &self.versions {
            let who = crate::versions::Who::new(&u.name, u.attempt);
            w.snapshot(who.clone(), crate::versions::Paths::All, "end");
            let screen = self.dir.join(&label).join("screen.txt");
            if let Ok(text) = std::fs::read_to_string(&screen)
                && !text.trim().is_empty()
            {
                w.transcript(who, text);
            }
        }
        // Replaced, finished or failed: the copied sign-in goes now.
        let _ = std::fs::remove_dir_all(signin_root(&self.dir).join(&label));
        u.signin_keys.clear();
        let dir = self.dir.join(&label);
        let said = std::mem::take(&mut u.said);
        self.finished.push(Finished { label, dir, said });
    }

    fn log_check(&mut self, plan: &Plan, i: usize, what: &str, ok: bool, why: &str) {
        if plan.observer.is_none() {
            return;
        }
        let u = &self.list[i];
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        self.checks.push(
            serde_json::json!({"at": at, "part": plan.productions[u.at].part,
            "production": u.production, "unit": u.name, "what": what, "ok": ok, "why": why}),
        );
        if self.checks.len() > 50 {
            self.checks.remove(0);
        }
    }

    /// Take a running unit off the field and line up its replacement.
    fn lose(&mut self, plan: &Plan, mux: &mut Mux, i: usize, why: &str, house_fault: bool) {
        self.log_check(plan, i, "replaced", false, why);
        // The state this attempt ends in, decided again below.
        let ending = match agent(plan, self.list[i].at) {
            Some(a) => {
                let house_deaths = self.list[i].house_deaths + u32::from(house_fault);
                let own_deaths = self.list[i]
                    .attempt
                    .saturating_sub(house_deaths + self.list[i].limit_deaths);
                if own_deaths > a.respawn || house_deaths > HOUSE_DEATHS {
                    "failed"
                } else {
                    "waiting"
                }
            }
            None => "kia",
        };
        self.capture_end(mux, i, ending, why);
        self.finish(i);
        let u = &mut self.list[i];
        if let Some(id) = u.pane.take() {
            let note = format!("KIA: {why}");
            mux.kill(id, &note);
            if let Some(pane) = mux.get_mut(id) {
                pane.note = note;
                pane.rev += 1;
            }
        }
        if let Some(a) = &mut self.agents {
            a.end(mux, &u.name);
        }
        self.houses.release(&u.house);
        self.kia += 1;
        u.note = why.to_owned();
        u.lost = why.to_owned();
        u.house_deaths += u32::from(house_fault);
        let Some(a) = agent(plan, u.at) else { return };
        // It may have finished just before it died: look before replacing it.
        u.checked = u.decision || u.redo || a.done.is_none();
        let own_deaths = u.attempt.saturating_sub(u.house_deaths + u.limit_deaths);
        if let Some(endpoint) = &self.endpoint {
            endpoint.drop_unit(&u.name);
        }
        if own_deaths > a.respawn || u.house_deaths > HOUSE_DEATHS {
            u.state = State::Failed;
            let text = format!("{why}; gave up after {} tries", u.attempt);
            mux.event("failed", &u.name, text);
        } else {
            u.state = State::Waiting;
            mux.event("kia", &u.name, why);
        }
    }

    fn win(&mut self, plan: &Plan, mux: &mut Mux, i: usize, why: &str) {
        if plan.productions[self.list[i].at].after.len() > 1 {
            self.log_check(plan, i, "merge", true, "");
        }
        self.notes(plan, &self.list[i]).close();
        self.capture_end(mux, i, "done", why);
        self.finish(i);
        let u = &mut self.list[i];
        if let Some(id) = u.pane {
            let note = format!("done: {why}");
            mux.kill(id, &note);
            if let Some(pane) = mux.get_mut(id) {
                pane.note = note;
                pane.rev += 1;
            }
            self.houses.release(&u.house);
        }
        if let Some(a) = &mut self.agents {
            a.end(mux, &u.name);
        }
        u.state = State::Done;
        // A win in the house ends its row of provider failures.
        self.houses.clear_failures(&u.house);
        if let Some(endpoint) = &self.endpoint {
            endpoint.drop_unit(&u.name);
        }
        u.note = why.to_owned();
        mux.event("done", &u.name, why);
        self.ask_review(plan, i);
    }

    /// Put a fresh unit on judging what unit `i` says it finished.
    fn ask_review(&mut self, plan: &Plan, i: usize) {
        let u = &self.list[i];
        if u.decision || agent(plan, u.at).is_none_or(|a| a.review.is_none()) {
            return;
        }
        let of = u.name.clone();
        let n = 1 + self.list.iter().filter(|r| r.review_of == of).count() as u32;
        let name = format!("{of}-review-{n}");
        let _ = std::fs::remove_file(self.dir.join(format!("{name}.answer")));
        let mut unit = blank_unit(name, u.production.clone(), n, u.at, true);
        unit.decision = true;
        unit.review_of = of;
        self.list.push(unit);
    }

    /// Whether a finished unit of this production still awaits its review.
    fn under_review(&self, at: usize) -> bool {
        self.list
            .iter()
            .any(|u| u.at == at && !u.review_of.is_empty() && !u.judged)
    }

    /// Act on the reviews that have ended: accept, send back, or give up.
    fn judge(&mut self, plan: &Plan, mux: &mut Mux) {
        for i in 0..self.list.len() {
            let r = &self.list[i];
            if r.review_of.is_empty() || r.judged || !matches!(r.state, State::Done | State::Failed)
            {
                continue;
            }
            let mut text = std::fs::read_to_string(self.dir.join(format!("{}.answer", r.name)))
                .unwrap_or_default();
            let of = r.review_of.clone();
            self.list[i].judged = true;
            for value in &plan.secrets {
                text = text.replace(value, "<secret>");
            }
            let text: String = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .filter(|c| !c.is_control())
                .take(2000)
                .collect();
            let Some(u) = self.list.iter_mut().find(|u| u.name == of) else {
                continue;
            };
            if u.state != State::Done {
                continue;
            }
            if text
                .strip_suffix('.')
                .unwrap_or(&text)
                .eq_ignore_ascii_case("yes")
            {
                u.objection.clear();
                mux.event("reviewed", &of, "accepted");
            } else if text.is_empty() {
                // No verdict is not a verdict against the work.
                mux.event("reviewed", &of, "no answer from the review");
            } else if u.reviews + 1 >= MAX_REVIEWS {
                u.state = State::Failed;
                u.note = format!("review still objects: {text}");
                mux.event("failed", &of, u.note.clone());
            } else {
                u.reviews += 1;
                u.objection = text.clone();
                u.state = State::Waiting;
                u.done = false;
                u.claimed = None;
                u.probing = false;
                u.last_look = false;
                u.checked = true;
                u.redo = true;
                u.attempt = 0;
                u.house_deaths = 0;
                u.limit_deaths = 0;
                // The check passed before the review did not like it, so
                // only the unit's own `h1 done` asks it again.
                u.next_done = Instant::now() + Duration::from_secs(86400);
                mux.event("sent_back", &of, text);
            }
        }
    }

    /// `h1 done` from inside a unit. A declared check still has the last word.
    pub fn claim(&mut self, plan: &Plan, name: &str) -> Result<String, String> {
        let u = self
            .list
            .iter_mut()
            .find(|u| u.name == name && u.state == State::Running)
            .ok_or_else(|| format!("no running unit {name}"))?;
        match (!u.decision)
            .then(|| agent(plan, u.at).and_then(|a| a.done.as_ref()))
            .flatten()
        {
            None => {
                u.done = true;
                Ok("done".into())
            }
            Some(_) => {
                u.next_done = Instant::now();
                u.claimed = Some(Instant::now());
                Ok("noted; the plan's done check decides".into())
            }
        }
    }

    fn check_job(&self, plan: &Plan, i: usize) -> Option<Job> {
        let u = &self.list[i];
        if u.decision {
            return None;
        }
        let check = agent(plan, u.at)?.done.clone()?;
        let fill = |text: &str| {
            bp::expand(text, |name| match name {
                "unit" => Some(u.name.clone()),
                "index" => Some(u.index.to_string()),
                "round" => Some(self.round.to_string()),
                _ => None,
            })
        };
        let check = match check {
            Check::File(f) => Check::File(fill(&f.display().to_string()).into()),
            Check::Cmd(c) => Check::Cmd(fill(&c)),
            other => other,
        };
        Some(Job::Done {
            unit: i,
            check,
            cwd: plan.productions[u.at].cwd.clone(),
            secrets: plan.productions[u.at].secrets.clone(),
        })
    }

    fn probe_houses(&mut self, plan: &Plan, now: Instant, jobs: &mut Vec<Job>) {
        for h in &plan.houses {
            let Some(check) = &h.probe else { continue };
            let waiting = self.list.iter().any(|u| {
                u.state == State::Waiting
                    && agent(plan, u.at).is_some_and(|a| {
                        if u.watch {
                            plan.observer.as_ref().is_some_and(|o| o.house == h.name)
                        } else if !u.review_of.is_empty() {
                            a.review.as_ref().is_some_and(|r| r.house == h.name)
                        } else if u.decision {
                            a.decide.as_ref().is_some_and(|d| d.house == h.name)
                        } else {
                            a.houses.contains(&h.name)
                        }
                    })
            });
            let at = self.house_probes.iter().position(|(n, ..)| n == &h.name);
            let due = at.is_none_or(|i| {
                let (_, next, busy) = &self.house_probes[i];
                !busy && now >= *next
            });
            if !waiting || !due {
                continue;
            }
            let entry = (h.name.clone(), now, true);
            match at {
                Some(i) => self.house_probes[i] = entry,
                None => self.house_probes.push(entry),
            }
            jobs.push(Job::House {
                name: h.name.clone(),
                check: check.clone(),
                secrets: h.secrets.clone(),
            });
        }
    }

    pub fn house_probed(&mut self, plan: &Plan, mux: &mut Mux, name: &str, ok: bool) {
        let cooldown = plan
            .houses
            .iter()
            .find(|h| h.name == name)
            .map_or(120, |h| h.cooldown_s);
        let now = Instant::now();
        if let Some(entry) = self.house_probes.iter_mut().find(|(n, ..)| n == name) {
            entry.1 = now + Duration::from_secs(cooldown);
            entry.2 = false;
        }
        let Some(slot) = self.houses.get(name) else {
            return;
        };
        let was_down = Houses::is_down(slot, now);
        if ok {
            // A probe only shows the address answers: a rest still runs out.
            slot.ready = true;
        } else {
            slot.ready = false;
            slot.down_until = Some(now + Duration::from_secs(cooldown));
            if !was_down {
                mux.event(
                    "house",
                    name,
                    format!("down: probe failed, retry in {cooldown}s"),
                );
            }
        }
    }

    /// Take a done check's answer. When it fails after the unit said it was
    /// done, returns the unit's name and what to tell it, once per claim.
    pub fn done_probed(
        &mut self,
        plan: &Plan,
        unit: usize,
        ok: bool,
        tail: &str,
    ) -> Option<(String, String)> {
        let message = (!ok).then(|| self.not_done(plan, unit, tail)).flatten();
        let u = self.list.get_mut(unit)?;
        // A check that began before the claim does not answer it.
        let answered = u.claimed.is_some_and(|at| u.asked_done >= at);
        if answered {
            u.claimed = None;
        }
        u.probing = false;
        u.next_done = Instant::now() + DONE_EVERY + u.asked_done.elapsed() * 2;
        if !u.checked {
            u.checked = true;
            if ok {
                u.done = true;
            }
        } else if ok && u.state == State::Running {
            u.done = true;
        }
        (answered && u.state == State::Running)
            .then_some(message)
            .flatten()
            .map(|text| (u.name.clone(), text))
    }

    /// Why a unit's done check failed, on one line: what is typed into a
    /// terminal must not press keys of its own.
    fn not_done(&self, plan: &Plan, unit: usize, tail: &str) -> Option<String> {
        let Some(Job::Done { check, .. }) = self.check_job(plan, unit) else {
            return None;
        };
        let why = match check {
            Check::File(f) => format!("the file {} does not exist.", f.display()),
            Check::Cmd(c) => format!("`{c}` failed: {}", tail.trim()),
            _ => "the done check failed.".to_owned(),
        };
        let why: String = why
            .lines()
            .collect::<Vec<_>>()
            .join(" / ")
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        Some(format!(
            "h1: not done yet: {why} Fix it, then run h1 done again."
        ))
    }

    pub fn acp(&mut self, mux: &mut Mux, owner: &str, out: crate::acp::Out) {
        if let crate::acp::Out::Session(session) = &out {
            if let (Some(agents), Some(endpoint)) = (&self.agents, &self.endpoint)
                && let Some((unit, servers)) = agents.unit_of(owner)
            {
                endpoint.bind(session.clone(), unit.to_owned(), servers.to_vec());
            }
            return;
        }
        if let crate::acp::Out::Text(t) = &out
            && let Some(name) = self
                .agents
                .as_ref()
                .and_then(|a| a.unit_of(owner))
                .map(|(unit, _)| unit.to_owned())
            && let Some(u) = self
                .list
                .iter_mut()
                .find(|u| u.name == name && u.state == State::Running)
        {
            u.heard = Instant::now(); // streaming text is the model talking
            let room = (1usize << 20).saturating_sub(u.said.len());
            let mut end = room.min(t.len());
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            u.said.push_str(&t[..end]);
        }
        let bodies = match &mut self.agents {
            Some(a) => a.handle(mux, owner, out),
            None => Vec::new(),
        };
        for (_, body) in &bodies {
            self.report(mux, body);
        }
    }

    fn said_yes(&self, name: &str) -> bool {
        Self::answer_in(&self.dir, name) == Some(true)
    }

    /// The yes/no a decision unit left in its answer file, if it left one.
    fn answer_in(dir: &Path, name: &str) -> Option<bool> {
        let text = std::fs::read_to_string(dir.join(format!("{name}.answer"))).ok()?;
        match text.trim().to_ascii_lowercase().as_str() {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        }
    }

    /// A decide line: one worker first, then a decision unit asks
    /// whether to add one more. Caps stay code: at most `queue`
    /// waiting or running, at most MAX_UNITS workers in all.
    fn ask(&mut self, plan: &Plan, mux: &mut Mux) {
        let mut still = Vec::new();
        for at in std::mem::take(&mut self.asking) {
            let Some(a) = agent(plan, at) else { continue };
            if a.decide.is_none() {
                continue;
            }
            loop {
                let workers = self
                    .list
                    .iter()
                    .filter(|u| u.at == at && !u.decision)
                    .count();
                let yes = self
                    .list
                    .iter()
                    .filter(|u| {
                        u.at == at
                            && u.decision
                            && matches!(u.state, State::Done | State::Failed)
                            && self.said_yes(&u.name)
                    })
                    .count();
                if workers > yes || workers >= MAX_UNITS as usize {
                    break;
                }
                let active = self
                    .list
                    .iter()
                    .filter(|u| {
                        u.at == at
                            && !u.decision
                            && matches!(u.state, State::Waiting | State::Running)
                    })
                    .count();
                let k = (1u32..)
                    .find(|k| {
                        !self
                            .list
                            .iter()
                            .any(|u| u.at == at && !u.decision && u.index == *k)
                    })
                    .unwrap_or(1);
                let prod = &plan.productions[at].name;
                let mut unit =
                    blank_unit(format!("{prod}-{k}"), prod.clone(), k, at, a.done.is_none());
                if active >= a.queue as usize {
                    unit.state = State::Queued;
                }
                mux.event("spawn-more", &unit.name, "decide answered yes");
                self.list.push(unit);
            }
            let workers: Vec<State> = self
                .list
                .iter()
                .filter(|u| u.at == at && !u.decision)
                .map(|u| u.state)
                .collect();
            let newest = self
                .list
                .iter()
                .filter(|u| u.at == at && u.decision)
                .max_by_key(|u| u.index);
            let stopped = workers.len() >= MAX_UNITS as usize
                || workers.iter().all(|s| *s == State::Failed)
                || newest.is_some_and(|u| {
                    matches!(u.state, State::Done | State::Failed) && !self.said_yes(&u.name)
                });
            if stopped {
                continue;
            }
            still.push(at);
            let asking_now = self.list.iter().any(|u| {
                u.at == at
                    && u.decision
                    && matches!(u.state, State::Queued | State::Waiting | State::Running)
            });
            let settled = !workers.is_empty()
                && workers
                    .iter()
                    .all(|s| !matches!(s, State::Queued | State::Waiting));
            if !asking_now && settled {
                let n = self
                    .list
                    .iter()
                    .filter(|u| u.at == at && u.decision)
                    .map(|u| u.index)
                    .max()
                    .unwrap_or(0)
                    + 1;
                let prod = &plan.productions[at].name;
                let mut unit = blank_unit(format!("{prod}-ask-{n}"), prod.clone(), n, at, true);
                unit.decision = true;
                let _ = std::fs::remove_file(self.dir.join(format!("{}.answer", unit.name)));
                self.list.push(unit);
            }
        }
        self.asking = still;
    }

    fn validate(&mut self, plan: &Plan, mux: &mut Mux) {
        let Some(first) = first_line(plan) else {
            self.validated = true;
            return;
        };
        let name = format!("observer-validate-{}-{}", self.round, self.tries + 1);
        match self.list.iter().position(|u| u.name == name) {
            None => {
                let done = self
                    .list
                    .iter()
                    .filter(|u| u.at == first && !u.decision)
                    .all(|u| u.state == State::Done);
                if done && !self.under_review(first) {
                    let _ = std::fs::remove_file(self.dir.join(format!("{name}.answer")));
                    let mut unit = blank_unit(name, "observer".into(), 1, first, true);
                    unit.decision = true;
                    unit.watch = true;
                    self.list.push(unit);
                } else if !done && !self.asking.contains(&first) && {
                    let mut units = self
                        .list
                        .iter()
                        .filter(|u| u.at == first && !u.decision)
                        .peekable();
                    units.peek().is_some()
                        && units.all(|u| matches!(u.state, State::Done | State::Failed))
                } {
                    // Nothing to validate and nothing left that could be.
                    self.validated = true;
                    self.watching = false;
                    self.met = Some(false);
                    mux.event("validated", "observer", "the first line failed");
                }
            }
            Some(i) if matches!(self.list[i].state, State::Done | State::Failed) => {
                let text = std::fs::read_to_string(self.dir.join(format!("{name}.answer")))
                    .unwrap_or_default();
                let text = text.trim().to_string();
                let bare = text.strip_suffix('.').unwrap_or(&text);
                if bare.eq_ignore_ascii_case("no") {
                    self.validated = true;
                    self.objection.clear();
                    mux.event("validated", "observer", "plan validated");
                } else if self.tries < 2 {
                    self.tries += 1;
                    self.objection = text.clone();
                    for u in self
                        .list
                        .iter_mut()
                        .filter(|u| u.at == first && !u.decision)
                    {
                        u.state = State::Waiting;
                        u.done = false;
                        u.checked = true;
                        u.redo = true;
                        u.attempt = 0;
                        u.next_done = Instant::now() + Duration::from_secs(86400);
                    }
                    mux.event("objection", "observer", text);
                } else {
                    for u in self
                        .list
                        .iter_mut()
                        .filter(|u| matches!(u.state, State::Waiting | State::Queued))
                    {
                        u.state = State::Failed;
                        u.note = format!("plan not validated: {text}");
                    }
                    self.asking.clear();
                    self.watching = false;
                    self.validated = true;
                    self.met = Some(false);
                }
            }
            Some(_) => {}
        }
    }

    fn observe(&mut self, plan: &Plan, mux: &mut Mux) {
        if !self.watching {
            return;
        }
        if !self.validated {
            self.validate(plan, mux);
            return;
        }
        if let Some(u) = self
            .list
            .iter()
            .find(|u| u.watch && u.name.starts_with("observer-ask-"))
        {
            if matches!(u.state, State::Done | State::Failed) {
                let name = u.name.clone();
                let yes = self.said_yes(&name);
                let rounds = plan.observer.as_ref().map_or(1, |o| o.rounds);
                if !yes && self.round < rounds {
                    self.round += 1;
                    self.list = first_units(plan);
                    self.asking = asking_lines(plan);
                    self.complete = false;
                    self.validated = plan.observer.as_ref().is_none_or(|o| o.validate.is_none());
                    self.tries = 0;
                    self.objection.clear();
                    mux.event(
                        "round",
                        "observer",
                        format!("round {} of {rounds}", self.round),
                    );
                } else {
                    self.met = Some(yes);
                    self.watching = false;
                }
            }
            return;
        }
        let lines_done = self.asking.is_empty()
            && !self.list.is_empty()
            && self
                .list
                .iter()
                .all(|u| matches!(u.state, State::Done | State::Failed));
        if !lines_done {
            return;
        }
        let Some(at) = (0..plan.productions.len())
            .rev()
            .find(|&at| agent(plan, at).is_some())
        else {
            self.watching = false;
            return;
        };
        let name = format!("observer-ask-{}", self.round);
        let _ = std::fs::remove_file(self.dir.join(format!("{name}.answer")));
        let mut unit = blank_unit(name, "observer".into(), 1, at, true);
        unit.decision = true;
        unit.watch = true;
        self.list.push(unit);
    }

    /// Promote queued units while a production has queue room. A unit
    /// that loses goes back to Waiting and keeps its slot; only Done or
    /// Failed frees one.
    fn admit(&mut self, plan: &Plan) {
        for at in 0..plan.productions.len() {
            let Some(a) = agent(plan, at) else { continue };
            let active = self
                .list
                .iter()
                .filter(|u| {
                    u.at == at && !u.decision && matches!(u.state, State::Waiting | State::Running)
                })
                .count();
            let room = (a.queue as usize).saturating_sub(active);
            for u in self
                .list
                .iter_mut()
                .filter(|u| u.at == at && u.state == State::Queued)
                .take(room)
            {
                u.state = State::Waiting;
            }
        }
    }

    /// A full disk is nobody's failure: hold new spawns, say so once,
    /// and carry on by itself once space is back. Running units and
    /// houses are untouched.
    fn disk_blocked(&mut self, plan: &Plan, mux: &mut Mux) -> bool {
        if self.min_free_mb == 0 {
            self.disk_low = false;
            return false;
        }
        let need = self.min_free_mb.saturating_mul(1024 * 1024);
        let low = [&plan.scope, &self.dir]
            .into_iter()
            .filter_map(|p| free_bytes(p).map(|free| (p, free)))
            .filter(|(_, free)| *free < need)
            .min_by_key(|(_, free)| *free);
        match low {
            Some((path, free)) => {
                if !self.disk_low {
                    self.disk_low = true;
                    mux.event(
                        "disk",
                        "",
                        format!(
                            "not spawning new units: {} has {} MB free, under H1_MIN_FREE_MB={} MB; waiting for space",
                            path.display(),
                            free / (1024 * 1024),
                            self.min_free_mb
                        ),
                    );
                }
                true
            }
            None => {
                self.disk_low = false;
                false
            }
        }
    }

    pub fn tick(&mut self, plan: &Plan, mux: &mut Mux, services: &Services, jobs: &mut Vec<Job>) {
        if let Some(a) = &mut self.agents {
            a.tick(mux);
        }
        self.take_jobs(plan, mux);
        self.admit(plan);
        self.ask(plan, mux);
        self.observe(plan, mux);
        let now = Instant::now();
        self.probe_houses(plan, now, jobs);
        for i in 0..self.list.len() {
            let u = &self.list[i];
            let (at, state) = (u.at, u.state);
            let Some(a) = agent(plan, at) else { continue };
            match state {
                State::Waiting => {
                    if self.list[i].done {
                        self.win(plan, mux, i, "already done: its check passes");
                        continue;
                    }
                    if !self.list[i].watch
                        && let Some(dep) = self.failed_dep(plan, at)
                    {
                        let why = format!("blocked: {dep} failed");
                        let u = &mut self.list[i];
                        u.state = State::Failed;
                        u.note = why.clone();
                        mux.event("failed", &u.name, why);
                        continue;
                    }
                    // Services are healthy before any agent spawns.
                    if !services.all_healthy() {
                        let svc = services.first_unhealthy().unwrap_or("");
                        self.list[i].note = format!("waiting: service {svc} not healthy");
                        continue;
                    }
                    if !self.list[i].watch
                        && let Some(dep) = self.waiting_dep(plan, at, services)
                    {
                        self.list[i].note = format!("waiting: {dep} not done");
                        continue;
                    }
                    if !self.list[i].checked {
                        if !self.list[i].probing
                            && let Some(job) = self.check_job(plan, i)
                        {
                            self.list[i].probing = true;
                            self.list[i].asked_done = now;
                            jobs.push(job);
                        }
                        self.list[i].note = "waiting: done check".into();
                        continue;
                    }
                    // The old terminal may still be dying (it ignored the
                    // polite signal; mux forces it after the grace). Wait
                    // for it: spawning now would be refused as a duplicate
                    // name and wrongly count a try and a house death.
                    if mux
                        .panes
                        .iter()
                        .any(|p| p.name == self.list[i].name && p.alive())
                    {
                        self.list[i].note = "waiting: old terminal still dying".into();
                        continue;
                    }
                    if self.disk_blocked(plan, mux) {
                        self.list[i].note = "waiting: low disk".into();
                        continue;
                    }
                    if now < self.next_spawn {
                        self.list[i].note = "waiting: next spawn slot".into();
                        continue;
                    }
                    let only;
                    let ladder: &[String] = if self.list[i].watch
                        && let Some(o) = &plan.observer
                    {
                        only = vec![o.house.clone()];
                        &only
                    } else if !self.list[i].review_of.is_empty()
                        && let Some(r) = &a.review
                    {
                        only = vec![r.house.clone()];
                        &only
                    } else if self.list[i].decision
                        && let Some(d) = &a.decide
                    {
                        only = vec![d.house.clone()];
                        &only
                    } else {
                        &a.houses
                    };
                    let Some(house) = self.houses.take(ladder, now) else {
                        self.list[i].note = self.houses.why_waiting(ladder, now);
                        continue;
                    };
                    self.next_spawn = now + Duration::from_millis(plan.spawn_every_ms);
                    self.spawn(plan, mux, i, house);
                }
                State::Running => self.watch(plan, mux, i, jobs, now),
                State::Queued => self.list[i].note = "waiting: in queue".into(),
                State::Done | State::Failed => {}
            }
        }
        // Before asking whether the run is over: a review may reopen a unit.
        self.judge(plan, mux);
        if !self.complete && !self.list.is_empty() && self.finished() {
            self.complete = true;
            let done = self.list.iter().filter(|u| u.state == State::Done).count();
            let failed = self.list.len() - done;
            mux.event(
                "complete",
                "",
                format!("{done} done, {failed} failed, {} KIA", self.kia),
            );
        }
    }

    /// Rest the unit's house and give the job to the next one.
    fn house_down(
        &mut self,
        plan: &Plan,
        mux: &mut Mux,
        i: usize,
        why: &str,
        now: Instant,
        screen: &str,
    ) {
        let name = self.list[i].house.clone();
        let reset = engine::reset_in(screen, local_secs_of_day());
        if let Some(house) = plan.houses.iter().find(|h| h.name == name) {
            let cooldown = Duration::from_secs(house.cooldown_s);
            let rest = self
                .houses
                .fail(&name, cooldown, reset, now)
                .unwrap_or(cooldown);
            let until = now + rest;
            if house.probe.is_some() {
                if let Some(slot) = self.houses.get(&name) {
                    slot.ready = false;
                }
                // Probe again once the rest is over, not before.
                if let Some(entry) = self.house_probes.iter_mut().find(|(n, ..)| n == &name) {
                    entry.1 = until;
                }
            }
            let clock = (local_secs_of_day() + rest.as_secs()) % 86_400;
            mux.event(
                "house",
                &name,
                format!(
                    "down: {why}; resting {}s until {:02}:{:02}",
                    rest.as_secs(),
                    clock / 3600,
                    (clock % 3600) / 60
                ),
            );
        }
        if reset.is_some() {
            // A named limit is nobody's failure: it counts toward neither
            // HOUSE_DEATHS nor the unit's respawn allowance.
            self.list[i].limit_deaths += 1;
            self.lose(plan, mux, i, why, false);
        } else {
            self.lose(plan, mux, i, why, true);
        }
    }

    /// Quiet once may be the unit; twice running in one house is the house.
    fn went_quiet(
        &mut self,
        plan: &Plan,
        mux: &mut Mux,
        i: usize,
        why: &str,
        now: Instant,
        screen: &str,
    ) {
        let u = &mut self.list[i];
        if u.stalled_in.as_ref() == Some(&u.house) {
            u.stalled_in = None;
            self.house_down(plan, mux, i, why, now, screen);
        } else {
            u.stalled_in = Some(u.house.clone());
            self.lose(plan, mux, i, why, false);
        }
    }

    fn watch(&mut self, plan: &Plan, mux: &mut Mux, i: usize, jobs: &mut Vec<Job>, now: Instant) {
        let u = &mut self.list[i];
        let Some(a) = agent(plan, u.at) else { return };
        let Some(house) = plan.houses.iter().find(|h| h.name == u.house) else {
            return;
        };
        if now >= u.next_done && !u.probing && !u.decision && a.done.is_some() {
            u.probing = true;
            u.asked_done = now;
            if let Some(job) = self.check_job(plan, i) {
                jobs.push(job);
            }
        }
        let u = &mut self.list[i];
        if now >= u.next_health && a.budget.is_some() && !u.reported {
            u.next_health = now + HEALTH_EVERY;
            let dir = self.dir.join(format!("{}.{}", u.name, u.attempt));
            u.tokens = health::tokens(&dir);
        }
        let Some(pane) = u.pane.and_then(|id| mux.get_mut(id)) else {
            self.lose(plan, mux, i, "terminal vanished", false);
            return;
        };
        // It left: let the done check have the last word before calling it KIA.
        if !pane.alive()
            && !u.done
            && !u.decision
            && a.done.is_some()
            && !(u.last_look && !u.probing)
        {
            if !u.probing {
                u.last_look = true;
                u.probing = true;
                u.asked_done = now;
                if let Some(job) = self.check_job(plan, i) {
                    jobs.push(job);
                }
            }
            return;
        }
        // A program that has not spoken for itself is read off its screen.
        let spoke = is_pi(&house.run) && !u.doing.is_empty();
        let tail = if !spoke && pane.alive() && pane.quiet() >= Duration::from_secs(10) {
            let text = pane.text().to_lowercase();
            screen_tail(&text)
        } else {
            String::new()
        };
        let prompt = owner_prompt(&tail);
        let spawn_ms = plan.observer.as_ref().map_or(SPAWN_MS, |o| o.spawn_ms);
        if spawn_ms > 0
            && prompt.is_none()
            && pane.alive()
            && !u.done
            && u.calls.is_empty()
            && u.tools.is_empty()
            && !u.reported
        {
            let limit = Duration::from_millis(spawn_ms);
            if pane.started.elapsed() >= limit && pane.quiet() >= limit {
                self.went_quiet(plan, mux, i, "observer: never started working", now, &tail);
                return;
            }
        }
        // A decision unit that left a yes/no answer is done, even when it
        // exited without claiming it through `h1 done`. A validate unit's
        // answer may instead be the reasons, so any non-empty answer counts.
        if u.decision
            && !pane.alive()
            && (Self::answer_in(&self.dir, &u.name).is_some()
                || ((u.name.starts_with("observer-validate-") || !u.review_of.is_empty())
                    && std::fs::read_to_string(self.dir.join(format!("{}.answer", u.name)))
                        .is_ok_and(|text| !text.trim().is_empty())))
        {
            u.done = true;
        }
        // pi units say themselves when the provider failed them.
        let reported = u.trouble.clone();
        let shown = house
            .fail
            .iter()
            .find(|f| {
                let last: Vec<&str> = tail.lines().take(8).collect();
                last.iter().any(|l| l.contains(&f.to_lowercase()))
            })
            .map(String::as_str);
        let trouble = reported.as_deref().or(shown);
        // Five good minutes in the house ends its row of failures.
        if trouble.is_none() && pane.started.elapsed() >= Duration::from_secs(300) {
            self.houses.clear_failures(&u.house);
        }
        let calls: Vec<Call> = u
            .calls
            .iter()
            .map(|(hash, tool)| Call { hash, tool })
            .collect();
        let verdict = engine::decide(
            &Seen {
                done: u.done,
                exit: pane.exit,
                killed: pane.note.strip_prefix("KIA: "),
                age: pane.started.elapsed(),
                quiet: pane.quiet(),
                tokens: u.tokens,
                compacted: u.compacted,
                trouble,
                prompt,
                silent: (u.reported && u.doing == "working").then(|| u.heard.elapsed()),
                tool_running: !u.tools.is_empty(),
                calls: &calls,
            },
            &Limits {
                stall: Duration::from_secs(a.stall_s),
                budget: a.budget,
                spin: a.spin,
                drift: a.drift,
                hang: secs("H1_HANG_S", Limits::default().hang),
                tool_max: secs("H1_TOOL_MAX_S", Limits::default().tool_max),
                prompt_grace: secs("H1_PROMPT_GRACE_S", Limits::default().prompt_grace),
                try_max: secs("H1_TRY_MAX_S", Limits::default().try_max),
            },
        );
        if !matches!(verdict, Verdict::Owner(_)) && u.note.starts_with("waiting on the owner") {
            u.note.clear();
        }
        match verdict {
            Verdict::Keep => {}
            Verdict::Owner(why) => {
                if u.note != why {
                    u.note = why.clone();
                    mux.event("owner", &u.name, why);
                }
            }
            Verdict::Done => self.win(plan, mux, i, "objective met"),
            Verdict::Compact => {
                let used = u.tokens.unwrap_or(0);
                if is_pi(&house.run) {
                    // The extension compacts at the next turn boundary.
                    u.compacted = true;
                    mux.event(
                        "compact",
                        &u.name,
                        format!("{used} tokens of {}", a.budget.unwrap_or(0)),
                    );
                } else if pane.quiet() >= Duration::from_secs(5)
                    && let Some(command) = &house.compact
                {
                    u.compacted = true;
                    let name = u.name.clone();
                    let _ = mux.send(&name, command.as_bytes());
                    let _ = mux.send(&name, b"\r");
                    mux.event(
                        "compact",
                        &name,
                        format!("{} tokens", u.tokens.unwrap_or(0)),
                    );
                }
            }
            Verdict::Kia(why) if why.starts_with("stalled") => {
                // A limit can show as silence: read its reset off the screen.
                let screen = format!("{}\n{tail}", trouble.unwrap_or(""));
                self.went_quiet(plan, mux, i, &why, now, &screen)
            }
            Verdict::Kia(why) => self.lose(plan, mux, i, &why, false),
            Verdict::HouseDown(why) => {
                let screen = format!("{}\n{tail}", trouble.unwrap_or(""));
                self.house_down(plan, mux, i, &why, now, &screen)
            }
        }
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::{owner_prompt, screen_tail};

    /// A screen in reading order, as `watch` hands it over: last
    /// non-empty lines, newest first, lower case.
    fn screen(lines: &[&str]) -> String {
        lines.iter().rev().copied().collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn real_dialogs_are_caught() {
        // Claude Code folder trust.
        assert_eq!(
            owner_prompt(&screen(&[
                "quick safety check: is this a project you created or one you trust?",
                "\u{276f} 1. yes, i trust this folder",
                "  2. no, exit",
                "enter to confirm \u{b7} esc to cancel",
            ])),
            Some("quick safety check: is this a project you created or one you trust")
        );
        // Claude Code tool permission, command above the question.
        assert_eq!(
            owner_prompt(&screen(&[
                "bash command",
                "  rm -rf build",
                "do you want to proceed?",
                "\u{276f} 1. yes",
                "  2. yes, auto-accept edits",
                "  3. no, and tell claude what to do differently (esc)",
            ])),
            Some("do you want to proceed")
        );
        // Claude Code bypass warning: no question, answers below.
        assert!(
            owner_prompt(&screen(&[
                "warning: claude code running in bypass permissions mode",
                "\u{276f} 1. no, exit",
                "  2. yes, i accept",
            ]))
            .is_some()
        );
        // Codex folder trust.
        assert_eq!(
            owner_prompt(&screen(&[
                "do you trust the contents of this directory? working with untrusted contents comes with higher risk",
                "\u{203a} 1. yes, continue",
                "  2. no, quit",
                "press enter to confirm or esc to cancel",
            ])),
            Some("do you trust the contents of this directory")
        );
        // Codex command approval.
        assert_eq!(
            owner_prompt(&screen(&[
                "would you like to run the following command?",
                "  cargo test",
                "\u{203a} 1. yes, proceed",
                "  2. yes, and don't ask again for this command",
                "  3. no, and tell codex what to do differently",
            ])),
            Some("would you like to run the following command")
        );
        // Gemini folder trust.
        assert_eq!(
            owner_prompt(&screen(&[
                "do you trust the files in this folder?",
                "1. trust folder",
                "2. trust parent folder",
                "3. don't trust",
            ])),
            Some("do you trust the files in this folder")
        );
        // Gemini tool confirmation.
        assert!(
            owner_prompt(&screen(&[
                "allow execution of: 'rm -rf build'?",
                "\u{25cf} 1. yes, allow once",
                "  2. yes, allow always",
                "  3. no, suggest changes (esc)",
            ]))
            .is_some()
        );
        // Antigravity (agy) tool confirmation, no question wording.
        assert_eq!(
            owner_prompt(&screen(&[
                "run this command?",
                "yes, allow once",
                "yes, allow for this conversation",
                "no, deny access",
            ])),
            Some("run this command?")
        );
        assert_eq!(
            owner_prompt(&screen(&[
                "allow calling this tool?",
                "yes, allow tool call",
                "no, deny permission",
            ])),
            Some("allow calling this tool")
        );
        // A dialog known only by its answers.
        assert_eq!(
            owner_prompt(&screen(&[
                "apply full access for this session",
                "yes, continue anyway",
                "go back without enabling full access",
            ])),
            Some("permission prompt")
        );
    }

    #[test]
    fn quoted_phrases_are_not_held() {
        // Prose discussing the prompt.
        assert_eq!(
            owner_prompt(&screen(&[
                "the dialog asks \"do you trust this folder\" before it starts",
                "we must never answer it, so the unit waits for the owner",
            ])),
            None
        );
        // Grep output over the phrase list itself.
        assert_eq!(
            owner_prompt(&screen(&[
                "src/units.rs:63:    \"do you trust\",",
                "src/units.rs:64:    \"trust this folder\",",
                "src/units.rs:66:    \"do you want to proceed\",",
            ])),
            None
        );
        // The unit asking its own question, then carrying on.
        assert_eq!(
            owner_prompt(&screen(&[
                "do you want to proceed with the refactor, or split it first?",
                "either way the tests stay green; splitting is safer",
            ])),
            None
        );
        // A quoted dialog in a blockquote.
        assert_eq!(
            owner_prompt(&screen(&[
                "> do you trust the files in this folder?",
                "> 1. trust folder",
                "> 2. don't trust",
            ])),
            None
        );
        // A quoted dialog in a fenced block.
        assert_eq!(
            owner_prompt(&screen(&[
                "```",
                "do you trust the contents of this directory?",
                "1. yes, continue",
                "2. no, quit",
                "```",
            ])),
            None
        );
        // A quoted dialog in indented code.
        assert_eq!(
            owner_prompt(&screen(&[
                "    do you want to proceed?",
                "    1. yes",
                "    2. no, exit",
            ])),
            None
        );
        // Phrase quoted, then work continues below it.
        assert_eq!(
            owner_prompt(&screen(&[
                "do you trust this folder? is what claude asks",
                "1. yes, i trust this folder is one answer",
                "2. no, exit is the other",
                "now checking the rest of the screen handling",
            ])),
            None
        );
        // A yes/no list that is not a permission dialog.
        assert_eq!(
            owner_prompt(&screen(&[
                "options for the report:",
                "- yes, include the timings",
                "- no, leave them out",
            ])),
            None
        );
    }

    #[test]
    fn a_dialog_in_a_box_is_caught() {
        let bottom = "\u{2570}\u{2500}\u{2500}\u{256f}";
        assert!(
            owner_prompt(&screen(&[
                "\u{2502} do you want to proceed?",
                "\u{2502} \u{276f} 1. yes",
                "\u{2502}   2. no, exit",
                bottom,
            ]))
            .is_some()
        );
        // Known by its key hint; the border is no fourth line below it.
        assert!(
            owner_prompt(&screen(&[
                "allow this command?",
                "  cargo test",
                "\u{2500}\u{2500}\u{2500}",
                "  in the workspace",
                "press enter to confirm",
            ]))
            .is_some()
        );
    }

    #[test]
    fn a_fence_cut_off_by_the_window_hides_only_what_it_holds() {
        let mut lines = vec!["```", "output"];
        lines.extend(["more output"; 8]);
        lines.extend(["```", "do you want to proceed?", "1. yes", "2. no, exit"]);
        // Newest first, as `screen_tail` reads it: the opener falls outside.
        let text = lines.join("\n");
        assert!(owner_prompt(&screen_tail(&text)).is_some(), "{text}");
        // A quote whose opener is outside the window stays a quote.
        let mut quoted = vec!["```", "do you want to proceed?", "1. yes", "2. no, exit"];
        quoted.extend(["x"; 10]);
        quoted.push("```");
        assert_eq!(owner_prompt(&screen_tail(&quoted.join("\n"))), None);
    }
}
