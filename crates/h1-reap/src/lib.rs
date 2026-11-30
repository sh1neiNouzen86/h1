//! Session lifecycle verdicts, retry backoff, and run budgets for h1.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::Duration;

/// What is known about one session at decision time.
#[derive(Debug, Clone, Copy)]
pub struct Observation<'a> {
    /// Last part of the session log.
    pub log_tail: &'a str,
    /// Current screen text.
    pub screen: &'a str,
    /// How long the screen has been unchanged.
    pub idle: Duration,
    /// A registry record for the session exists.
    pub record_present: bool,
    /// The session host answers on its socket.
    pub host_alive: bool,
    /// The hosted program's process is running.
    pub process_alive: bool,
    /// How long no file under the session's directory has been edited, capped at the session's
    /// age. `None` when unknown (no directory, or the session was not asked to be checked).
    pub since_edit: Option<Duration>,
}

/// Thresholds and caps governing lifecycle decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Idle time after which a done-looking session counts as finished.
    pub ttl: Duration,
    /// Idle time after which a session with open work counts as stalled.
    pub stall_limit: Duration,
    /// Maximum renewal attempts before giving up.
    pub attempt_cap: u32,
    /// Time with no file edited after which a busy-looking session counts as spinning, or `None`
    /// to not look for it. A stalled-screen check alone misses a helper that keeps redrawing its
    /// todo list while editing nothing.
    pub spin_limit: Option<Duration>,
    /// Time a session must stay active before its failed attempts are forgiven.
    pub settle: Duration,
    /// Length of the window in which `max_runs` is counted.
    pub window: Duration,
    /// Most renew/recover actions on one session within `window`, however often its attempts reset.
    pub max_runs: u32,
    /// Most effects handed out per tick; the rest wait in the queue for the next tick.
    pub max_effects: usize,
}

impl Default for Policy {
    /// Default policy: 10 minute ttl, 30 minute stall limit, 5 attempts, spin check off, attempts
    /// forgiven after 10 active minutes, at most 6 actions per session per 10 minutes, 8 effects per tick.
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(600),
            stall_limit: Duration::from_secs(1800),
            attempt_cap: 5,
            spin_limit: None,
            settle: Duration::from_secs(600),
            window: Duration::from_secs(600),
            max_runs: 6,
            max_effects: 8,
        }
    }
}

/// Why a session failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailReason {
    /// The session hit an API or proxy error.
    ApiError,
    /// The hosted program exited while its host is alive.
    ProcessExited,
    /// The session host is gone while a record for it exists.
    HostGone,
    /// The session is idle past the stall limit with open work.
    Stalled,
    /// The screen is busy but no file has been edited for the spin limit.
    Spinning,
}

/// Lifecycle verdict for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The session is still running normally.
    Active,
    /// The session finished its work.
    Finished,
    /// The session failed for the given reason.
    Failed(FailReason),
}

/// Returns true if any line starts with an unchecked todo marker.
pub fn has_open_todo(screen: &str) -> bool {
    screen.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("[ ]")
            || trimmed.starts_with("- [ ]")
            || trimmed.starts_with("* [ ]")
            || trimmed.starts_with('☐')
    })
}

/// Returns true if a character counts as part of a word.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Returns true if the log tail says the session is done.
pub fn log_says_done(log_tail: &str) -> bool {
    if log_tail.contains("LAB-DONE") || log_tail.contains("queue 0 open") {
        return true;
    }
    log_tail.match_indices("DONE").any(|(idx, _)| {
        let before_word = log_tail[..idx].chars().last().is_some_and(is_word_char);
        let after_word = log_tail[idx + 4..].chars().next().is_some_and(is_word_char);
        !before_word && !after_word
    })
}

/// Returns true if one line is an API or proxy error: it contains `Error:` and the whole word
/// `api` or `proxy` (any case). Whole words only, so "capital" or "rapid" never count, and both
/// on one line, so an unrelated error elsewhere on screen cannot trigger a renewal.
fn is_api_error_line(line: &str) -> bool {
    let lower = line.to_lowercase();
    // A proxy that reports its own failure without an `Error:` prefix (seen: "Muse communication failed").
    if lower.contains("communication failed") {
        return true;
    }
    line.contains("Error:")
        && lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word == "api" || word == "proxy")
}

/// A screen that changed within this long counts as busy, which is what separates a spinning
/// session (busy, editing nothing) from a waiting one (quiet).
const BUSY_IDLE: Duration = Duration::from_secs(60);

/// Classifies a session as active, finished, or failed under a policy.
pub fn classify(obs: &Observation, policy: &Policy) -> Verdict {
    // A done-looking session is finished once it has been idle for the ttl, or at once when its
    // program or host is already gone: an agent that prints DONE and exits must not be renewed.
    let done = log_says_done(obs.log_tail) && !has_open_todo(obs.screen);
    let gone = !obs.process_alive || !obs.host_alive;
    if done && (obs.idle >= policy.ttl || gone) {
        return Verdict::Finished;
    }
    let lines: Vec<&str> = obs.screen.lines().collect();
    let start = lines.len().saturating_sub(20);
    let last = &lines[start..];
    if last.iter().any(|line| is_api_error_line(line)) {
        return Verdict::Failed(FailReason::ApiError);
    }
    if obs.host_alive && !obs.process_alive {
        return Verdict::Failed(FailReason::ProcessExited);
    }
    if obs.record_present && !obs.host_alive {
        return Verdict::Failed(FailReason::HostGone);
    }
    if obs.idle > policy.stall_limit && has_open_todo(obs.screen) {
        return Verdict::Failed(FailReason::Stalled);
    }
    if let (Some(limit), Some(since)) = (policy.spin_limit, obs.since_edit)
        && since > limit
        && obs.idle < BUSY_IDLE
    {
        return Verdict::Failed(FailReason::Spinning);
    }
    Verdict::Active
}

/// Retry delay for an attempt number, doubling from 5s and capped at 10 minutes.
pub fn backoff(attempt: u32) -> Duration {
    let secs = match attempt {
        0 => 5,
        1 => 10,
        2 => 20,
        3 => 40,
        4 => 80,
        5 => 160,
        6 => 320,
        _ => 600,
    };
    Duration::from_secs(secs)
}

/// Returns true if another renewal attempt is allowed under the policy.
pub fn may_renew(attempts: u32, policy: &Policy) -> bool {
    attempts < policy.attempt_cap
}

/// Limits on how many sessions and tokens a run may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Budget {
    /// Maximum live sessions, or None for unlimited.
    pub max_sessions: Option<usize>,
    /// Maximum tokens used, or None for unlimited.
    pub max_tokens: Option<u64>,
}

/// Why a new session was refused by a budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetError {
    /// The session limit was reached.
    Sessions { limit: usize, live: usize },
    /// A plan of `new` sessions would take the total past the session limit.
    Plan { limit: usize, live: usize, new: usize },
    /// The token limit was reached.
    Tokens { limit: u64, used: u64 },
}

impl fmt::Display for BudgetError {
    /// Formats the budget error as a short human-readable message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sessions { limit, live } => {
                write!(f, "session limit {limit} reached ({live} live)")
            }
            Self::Plan { limit, live, new } => {
                write!(
                    f,
                    "session limit {limit}: {live} live + {new} to open is {}",
                    live + new
                )
            }
            Self::Tokens { limit, used } => {
                write!(f, "token limit {limit} reached ({used} used)")
            }
        }
    }
}

impl std::error::Error for BudgetError {}

impl Budget {
    /// Refuses a plan that would open `new` sessions on top of `live` ones past the session limit.
    pub fn check_plan(&self, live: usize, new: usize) -> Result<(), BudgetError> {
        match self.max_sessions {
            Some(limit) if live + new > limit => Err(BudgetError::Plan { limit, live, new }),
            _ => Ok(()),
        }
    }

    /// Refuses a new session when a session or token limit is reached.
    pub fn check_spawn(&self, live_sessions: usize, tokens_used: u64) -> Result<(), BudgetError> {
        if let Some(limit) = self.max_sessions
            && live_sessions >= limit
        {
            return Err(BudgetError::Sessions {
                limit,
                live: live_sessions,
            });
        }
        if let Some(limit) = self.max_tokens
            && tokens_used >= limit
        {
            return Err(BudgetError::Tokens {
                limit,
                used: tokens_used,
            });
        }
        Ok(())
    }
}


/// Which command is driving the supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `h1 reap`: park finished sessions, touch nothing else.
    Reap,
    /// `h1 guard`: re-arm failed sessions, leave finished ones alone.
    Guard,
}

/// One thing the supervisor wants done. Effects are only ever queued and handed to the caller;
/// nothing here calls out, so no effect can re-enter the supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Stop a finished session.
    Stop { name: String },
    /// Re-arm a failed session in place.
    Renew {
        name: String,
        attempt: u32,
        reason: FailReason,
    },
    /// Reopen a session whose host is gone.
    Recover { name: String, attempt: u32 },
    /// Give up on a session that used up its attempts.
    GiveUp { name: String, attempts: u32 },
    /// Stop acting on a session that hit the runs-per-window cap, until the window has room.
    Suspend { name: String, runs: u32 },
}

impl Effect {
    /// The session the effect is about.
    pub fn name(&self) -> &str {
        match self {
            Self::Stop { name }
            | Self::Renew { name, .. }
            | Self::Recover { name, .. }
            | Self::GiveUp { name, .. }
            | Self::Suspend { name, .. } => name,
        }
    }

    /// What the effect does, as a verb, for "would ..." lines.
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Stop { .. } => "stop",
            Self::Renew { .. } => "renew",
            Self::Recover { .. } => "recover",
            Self::GiveUp { .. } => "give up on",
            Self::Suspend { .. } => "suspend",
        }
    }

    /// Short event kind for logs and the run record.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Stop { .. } => "finished",
            Self::Renew { .. } => "renewed",
            Self::Recover { .. } => "recovered",
            Self::GiveUp { .. } => "gave-up",
            Self::Suspend { .. } => "suspended",
        }
    }

    /// One-line explanation for logs and the run record.
    pub fn detail(&self) -> String {
        match self {
            Self::Stop { .. } => "log says done and the session is idle".to_owned(),
            Self::Renew {
                attempt, reason, ..
            } => format!("{reason:?}, renew attempt {attempt}"),
            Self::Recover { attempt, .. } => format!("host gone, recover attempt {attempt}"),
            Self::GiveUp { attempts, .. } => format!("still failing after {attempts} attempts"),
            Self::Suspend { runs, .. } => format!("{runs} actions in the window, waiting"),
        }
    }
}

/// What the supervisor remembers about one session.
#[derive(Debug, Default)]
struct Track {
    attempts: u32,
    not_before: Duration,
    finished: bool,
    gave_up: bool,
    suspended: bool,
    active_since: Option<Duration>,
    runs: VecDeque<Duration>,
}

/// Decides, tick by tick, what to do about each session. One queue, one caller loop:
/// `tick` turns verdicts into queued effects and hands out at most `max_effects` of them.
#[derive(Debug)]
pub struct Supervisor {
    policy: Policy,
    tracks: HashMap<String, Track>,
    queue: VecDeque<Effect>,
}

impl Supervisor {
    /// A supervisor with nothing remembered.
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            tracks: HashMap::new(),
            queue: VecDeque::new(),
        }
    }

    /// True when there is something tracked and every tracked session is finished or given up on,
    /// so a loop driving the supervisor has nothing left to do.
    pub fn settled(&self) -> bool {
        !self.tracks.is_empty() && self.tracks.values().all(|t| t.finished || t.gave_up)
    }

    /// Number of effects waiting for a later tick.
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    /// One pass: decide every session, then hand out the next effects, oldest first.
    /// `now` is the time since the caller's loop began.
    pub fn tick(&mut self, now: Duration, mode: Mode, seen: &[(String, Verdict)]) -> Vec<Effect> {
        for (name, verdict) in seen {
            self.decide(now, mode, name, verdict);
        }
        let take = self.policy.max_effects.min(self.queue.len());
        self.queue.drain(..take).collect()
    }

    fn decide(&mut self, now: Duration, mode: Mode, name: &str, verdict: &Verdict) {
        let policy = self.policy;
        let track = self.tracks.entry(name.to_owned()).or_default();
        if track.finished {
            return;
        }
        match verdict {
            Verdict::Active => {
                let since = *track.active_since.get_or_insert(now);
                if now.saturating_sub(since) >= policy.settle {
                    track.attempts = 0;
                    track.gave_up = false;
                }
            }
            Verdict::Finished => {
                track.active_since = None;
                if mode == Mode::Reap {
                    track.finished = true;
                    self.queue.push_back(Effect::Stop { name: name.to_owned() });
                }
            }
            Verdict::Failed(reason) => {
                track.active_since = None;
                if mode == Mode::Guard {
                    Self::decide_failed(&policy, track, now, name, reason, &mut self.queue);
                }
            }
        }
    }

    fn decide_failed(
        policy: &Policy,
        track: &mut Track,
        now: Duration,
        name: &str,
        reason: &FailReason,
        queue: &mut VecDeque<Effect>,
    ) {
        if track.gave_up || now < track.not_before {
            return;
        }
        if !may_renew(track.attempts, policy) {
            track.gave_up = true;
            queue.push_back(Effect::GiveUp {
                name: name.to_owned(),
                attempts: track.attempts,
            });
            return;
        }
        while track
            .runs
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= policy.window)
        {
            track.runs.pop_front();
        }
        if track.runs.len() as u32 >= policy.max_runs {
            if !track.suspended {
                track.suspended = true;
                queue.push_back(Effect::Suspend {
                    name: name.to_owned(),
                    runs: track.runs.len() as u32,
                });
            }
            return;
        }
        track.suspended = false;
        track.runs.push_back(now);
        track.not_before = now + backoff(track.attempts);
        track.attempts += 1;
        let attempt = track.attempts;
        queue.push_back(match reason {
            FailReason::HostGone => Effect::Recover {
                name: name.to_owned(),
                attempt,
            },
            other => Effect::Renew {
                name: name.to_owned(),
                attempt,
                reason: other.clone(),
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_obs() -> Observation<'static> {
        Observation {
            log_tail: "",
            screen: "",
            idle: Duration::ZERO,
            record_present: false,
            host_alive: true,
            process_alive: true,
            since_edit: None,
        }
    }

    #[test]
    fn classify_finished() {
        let mut obs = base_obs();
        obs.log_tail = "work complete LAB-DONE";
        obs.idle = Duration::from_secs(600);
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Finished);
    }

    #[test]
    fn classify_api_error() {
        let mut obs = base_obs();
        obs.screen = "working\nError: API request failed";
        assert_eq!(
            classify(&obs, &Policy::default()),
            Verdict::Failed(FailReason::ApiError)
        );
    }

    #[test]
    fn classify_api_error_proxy_lowercase() {
        let mut obs = base_obs();
        obs.screen = "Error: proxy unreachable";
        assert_eq!(
            classify(&obs, &Policy::default()),
            Verdict::Failed(FailReason::ApiError)
        );
    }

    #[test]
    fn api_error_needs_whole_words_on_the_error_line() {
        let mut obs = base_obs();
        // "capital" contains "api" but is not the word; the second line is unrelated to the error.
        obs.screen = "Error: build failed\nthe capital of France";
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
        obs.screen = "Error: build failed\nAPI docs are open in another tab";
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
        obs.screen = "rapid progress, Error: none";
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
        // the proxy's own wording counts too, without the `Error:` prefix.
        for text in ["API Error: 529 overloaded", "Muse communication failed", "  muse Communication Failed (retrying)"] {
            obs.screen = text;
            assert_eq!(
                classify(&obs, &Policy::default()),
                Verdict::Failed(FailReason::ApiError),
                "{text}"
            );
        }
    }

    #[test]
    fn classify_api_error_outside_last_20_lines() {
        let mut obs = base_obs();
        let mut screen = String::from("Error: API failed\n");
        for i in 0..25 {
            screen.push_str(&format!("line {i}\n"));
        }
        obs.screen = Box::leak(screen.into_boxed_str());
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
    }

    #[test]
    fn classify_process_exited() {
        let mut obs = base_obs();
        obs.process_alive = false;
        assert_eq!(
            classify(&obs, &Policy::default()),
            Verdict::Failed(FailReason::ProcessExited)
        );
    }

    #[test]
    fn classify_host_gone() {
        let mut obs = base_obs();
        obs.record_present = true;
        obs.host_alive = false;
        assert_eq!(
            classify(&obs, &Policy::default()),
            Verdict::Failed(FailReason::HostGone)
        );
    }

    #[test]
    fn classify_stalled() {
        let mut obs = base_obs();
        obs.screen = "- [ ] finish the report";
        obs.idle = Duration::from_secs(1801);
        assert_eq!(
            classify(&obs, &Policy::default()),
            Verdict::Failed(FailReason::Stalled)
        );
    }

    #[test]
    fn classify_active() {
        let obs = base_obs();
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
    }

    #[test]
    fn finished_beats_api_error() {
        let mut obs = base_obs();
        obs.log_tail = "LAB-DONE";
        obs.screen = "Error: API failed";
        obs.idle = Duration::from_secs(600);
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Finished);
    }

    #[test]
    fn done_with_open_todo_is_not_finished() {
        let mut obs = base_obs();
        obs.log_tail = "DONE";
        obs.screen = "[ ] still open";
        obs.idle = Duration::from_secs(600);
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
    }

    #[test]
    fn undone_alone_is_not_done() {
        assert!(!log_says_done("UNDONE"));
        let mut obs = base_obs();
        obs.log_tail = "UNDONE";
        obs.idle = Duration::from_secs(600);
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
    }

    #[test]
    fn idle_just_below_ttl_is_not_finished() {
        let mut obs = base_obs();
        obs.log_tail = "LAB-DONE";
        obs.idle = Duration::from_secs(599);
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Active);
    }

    #[test]
    fn has_open_todo_markers() {
        assert!(has_open_todo("[ ] task"));
        assert!(has_open_todo("  - [ ] task"));
        assert!(has_open_todo("\t* [ ] task"));
        assert!(has_open_todo("☐ task"));
        assert!(has_open_todo("  ☐ task"));
        assert!(!has_open_todo("[x] done"));
        assert!(!has_open_todo("- [x] done"));
        assert!(!has_open_todo("no todos here"));
        assert!(!has_open_todo(""));
    }

    #[test]
    fn log_says_done_cases() {
        assert!(log_says_done("LAB-DONE"));
        assert!(log_says_done("task DONE."));
        assert!(log_says_done("(DONE)"));
        assert!(log_says_done("queue 0 open"));
        assert!(!log_says_done("DONEZO"));
        assert!(!log_says_done("UNDONE"));
        assert!(!log_says_done("done"));
        assert!(!log_says_done("lab-done"));
        assert!(!log_says_done("queue 1 open"));
        assert!(!log_says_done(""));
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff(0), Duration::from_secs(5));
        assert_eq!(backoff(1), Duration::from_secs(10));
        assert_eq!(backoff(2), Duration::from_secs(20));
        assert_eq!(backoff(3), Duration::from_secs(40));
        assert_eq!(backoff(6), Duration::from_secs(320));
        assert_eq!(backoff(7), Duration::from_secs(600));
        assert_eq!(backoff(100), Duration::from_secs(600));
        assert_eq!(backoff(u32::MAX), Duration::from_secs(600));
    }

    #[test]
    fn may_renew_at_cap() {
        let policy = Policy::default();
        assert!(may_renew(0, &policy));
        assert!(may_renew(4, &policy));
        assert!(!may_renew(5, &policy));
        assert!(!may_renew(6, &policy));
    }

    #[test]
    fn budget_unlimited() {
        let budget = Budget {
            max_sessions: None,
            max_tokens: None,
        };
        assert!(budget.check_spawn(100, 1_000_000).is_ok());
    }

    #[test]
    fn budget_session_limit_hit() {
        let budget = Budget {
            max_sessions: Some(4),
            max_tokens: None,
        };
        assert_eq!(
            budget.check_spawn(4, 0),
            Err(BudgetError::Sessions { limit: 4, live: 4 })
        );
        assert!(budget.check_spawn(3, 0).is_ok());
        // a plan is refused as a whole, counting what is already live.
        assert!(budget.check_plan(1, 3).is_ok());
        let refused = budget.check_plan(2, 3).unwrap_err();
        assert_eq!(refused, BudgetError::Plan { limit: 4, live: 2, new: 3 });
        assert_eq!(refused.to_string(), "session limit 4: 2 live + 3 to open is 5");
        assert!(Budget::default().check_plan(100, 100).is_ok());
    }

    #[test]
    fn budget_token_limit_hit() {
        let budget = Budget {
            max_sessions: None,
            max_tokens: Some(1000),
        };
        assert_eq!(
            budget.check_spawn(0, 1000),
            Err(BudgetError::Tokens {
                limit: 1000,
                used: 1000
            })
        );
        assert!(budget.check_spawn(0, 999).is_ok());
    }

    #[test]
    fn budget_sessions_checked_before_tokens() {
        let budget = Budget {
            max_sessions: Some(4),
            max_tokens: Some(1000),
        };
        assert_eq!(
            budget.check_spawn(4, 1000),
            Err(BudgetError::Sessions { limit: 4, live: 4 })
        );
        assert_eq!(
            format!("{}", BudgetError::Sessions { limit: 4, live: 4 }),
            "session limit 4 reached (4 live)"
        );
    }

    #[test]
    fn policy_defaults() {
        let policy = Policy::default();
        assert_eq!(policy.ttl, Duration::from_secs(600));
        assert_eq!(policy.stall_limit, Duration::from_secs(1800));
        assert_eq!(policy.attempt_cap, 5);
        assert_eq!(policy.spin_limit, None);
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn failed(reason: FailReason) -> Vec<(String, Verdict)> {
        vec![("w".to_owned(), Verdict::Failed(reason))]
    }

    fn state(verdict: Verdict) -> Vec<(String, Verdict)> {
        vec![("w".to_owned(), verdict)]
    }

    #[test]
    fn spinning_is_busy_screen_and_no_edit_and_an_enabled_limit() {
        let spin = Verdict::Failed(FailReason::Spinning);
        let on = Policy {
            spin_limit: Some(secs(900)),
            ..Policy::default()
        };
        // (spin limit enabled, since_edit seconds, idle seconds, expected)
        let rows = [
            (true, Some(901), 5, spin.clone()),
            (true, Some(900), 5, Verdict::Active),
            (true, Some(901), 61, Verdict::Active),
            (true, None, 5, Verdict::Active),
            (false, Some(99_999), 5, Verdict::Active),
        ];
        for (enabled, since, idle, want) in rows {
            let mut obs = base_obs();
            obs.since_edit = since.map(secs);
            obs.idle = secs(idle);
            let policy = if enabled { on } else { Policy::default() };
            assert_eq!(classify(&obs, &policy), want, "{since:?} idle {idle}");
        }
    }

    #[test]
    fn guard_renews_with_backoff_then_gives_up_once() {
        let mut sup = Supervisor::new(Policy::default());
        let mut seen = Vec::new();
        // One failing look every 5 s for 10 minutes: only the backoff spacing lets an action through.
        for tick in 0..=120u64 {
            for effect in sup.tick(secs(tick * 5), Mode::Guard, &failed(FailReason::Stalled)) {
                seen.push((tick * 5, effect.kind()));
            }
        }
        let at: Vec<u64> = seen.iter().map(|(t, _)| *t).collect();
        // attempts at 0, 5, 15, 35, 75 s (5, 10, 20, 40 s apart), then one give-up and silence.
        assert_eq!(at, vec![0, 5, 15, 35, 75, 155]);
        assert_eq!(seen[4].1, "renewed");
        assert_eq!(seen[5].1, "gave-up");
    }

    #[test]
    fn host_gone_recovers_and_finished_is_never_rearmed() {
        let mut sup = Supervisor::new(Policy::default());
        let first = sup.tick(secs(0), Mode::Guard, &failed(FailReason::HostGone));
        assert!(matches!(first[..], [Effect::Recover { attempt: 1, .. }]));
        assert!(!sup.settled());
        // reap stops a finished session exactly once, and guard never stops anything.
        let mut reaper = Supervisor::new(Policy::default());
        assert!(reaper.tick(secs(0), Mode::Guard, &state(Verdict::Finished)).is_empty());
        let stop = reaper.tick(secs(1), Mode::Reap, &state(Verdict::Finished));
        assert_eq!(stop, vec![Effect::Stop { name: "w".into() }]);
        assert!(reaper.tick(secs(2), Mode::Reap, &state(Verdict::Finished)).is_empty());
        assert!(reaper.tick(secs(3), Mode::Reap, &failed(FailReason::Stalled)).is_empty());
        // a reaped session is never re-armed, even by a guard sharing the supervisor.
        assert!(reaper.tick(secs(4), Mode::Guard, &failed(FailReason::HostGone)).is_empty());
        assert!(reaper.settled());
    }

    #[test]
    fn done_and_gone_is_finished_not_failed() {
        let mut obs = base_obs();
        obs.log_tail = "LAB-DONE";
        obs.process_alive = false;
        assert_eq!(classify(&obs, &Policy::default()), Verdict::Finished);
        obs.screen = "[ ] still open";
        assert_eq!(
            classify(&obs, &Policy::default()),
            Verdict::Failed(FailReason::ProcessExited)
        );
    }

    #[test]
    fn window_caps_actions_even_when_attempts_keep_resetting() {
        let policy = Policy {
            settle: secs(1),
            window: secs(100),
            max_runs: 3,
            ..Policy::default()
        };
        let mut sup = Supervisor::new(policy);
        let mut kinds = Vec::new();
        // fail, recover for a second (resets attempts), fail again: ten rounds inside 100 s.
        for round in 0..10u64 {
            let t = round * 10;
            kinds.extend(sup.tick(secs(t), Mode::Guard, &failed(FailReason::Stalled)));
            sup.tick(secs(t + 3), Mode::Guard, &state(Verdict::Active));
            sup.tick(secs(t + 5), Mode::Guard, &state(Verdict::Active));
        }
        let renewed = kinds.iter().filter(|e| e.kind() == "renewed").count();
        let suspended = kinds.iter().filter(|e| e.kind() == "suspended").count();
        assert_eq!((renewed, suspended), (3, 1));
        // the window slides: well after it, actions resume.
        let later = sup.tick(secs(400), Mode::Guard, &failed(FailReason::Stalled));
        assert!(matches!(later[..], [Effect::Renew { attempt: 1, .. }]));
    }

    #[test]
    fn tick_hands_out_at_most_max_effects_and_keeps_the_rest_queued() {
        let policy = Policy {
            max_effects: 2,
            ..Policy::default()
        };
        let mut sup = Supervisor::new(policy);
        let seen: Vec<(String, Verdict)> = (0..5)
            .map(|i| (format!("w{i}"), Verdict::Failed(FailReason::ApiError)))
            .collect();
        assert_eq!(sup.tick(secs(0), Mode::Guard, &seen).len(), 2);
        assert_eq!(sup.pending(), 3);
        assert_eq!(sup.tick(secs(1), Mode::Guard, &[]).len(), 2);
        assert_eq!(sup.tick(secs(2), Mode::Guard, &[]).len(), 1);
        assert_eq!(sup.pending(), 0);
    }
}
