//! Session lifecycle verdicts, retry backoff, and run budgets for h1.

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
}

impl Default for Policy {
    /// Default policy: 10 minute ttl, 30 minute stall limit, 5 attempts.
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(600),
            stall_limit: Duration::from_secs(1800),
            attempt_cap: 5,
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
    line.contains("Error:")
        && line
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word == "api" || word == "proxy")
}

/// Classifies a session as active, finished, or failed under a policy.
pub fn classify(obs: &Observation, policy: &Policy) -> Verdict {
    if log_says_done(obs.log_tail) && !has_open_todo(obs.screen) && obs.idle >= policy.ttl {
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
            Self::Tokens { limit, used } => {
                write!(f, "token limit {limit} reached ({used} used)")
            }
        }
    }
}

impl std::error::Error for BudgetError {}

impl Budget {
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
        obs.screen = "API Error: 529 overloaded";
        assert_eq!(
            classify(&obs, &Policy::default()),
            Verdict::Failed(FailReason::ApiError)
        );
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
    }
}
