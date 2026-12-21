//! Lifecycle event folding (T121 design 1): the wrapper is the source of truth.
//!
//! H1 launches and wraps every agent, so the wrapper emits lifecycle events (started,
//! turn-begin, turn-end, error, exited, killed) and state is FOLDED from them. A pure
//! function over an event log plus an injected clock (`now_ms`); no I/O, no globals.
//! Screen/log heuristics are fallback only, for foreign agents that cannot emit
//! (their state is [`FoldState::Inferred`]).
//!
//! Rules:
//! - turn-begin..turn-end = working; activity (PTY output) also counts as working.
//! - after turn-end = idle (quiet, never stalled).
//! - error = errored.
//! - exited/killed = KIA immediately, with a persistent tombstone.
//! - stalled = turn-begin seen but no event/output past `stalled_ms`.
//! - host gone (pid gone + socket closed on 2 polls) = KIA cause `host-gone`, never stalled.
//! - no lifecycle events at all = foreign agent, state inferred elsewhere.

use serde::{Deserialize, Serialize};

/// Lifecycle events emitted by the wrapper (or wired from agent hooks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum LifecycleEvent {
    /// The wrapper started the agent process.
    Started { ts_ms: u64 },
    /// A turn began (hook or wrapper marker).
    TurnBegin { ts_ms: u64 },
    /// A turn ended.
    TurnEnd { ts_ms: u64 },
    /// The agent or provider reported an error; `reason` is free text.
    Error { reason: String, ts_ms: u64 },
    /// The process exited on its own.
    Exited { code: Option<i32>, ts_ms: u64 },
    /// The process was killed.
    Killed { cause: String, ts_ms: u64 },
    /// Raw PTY activity (fallback signal for agents without hooks).
    Activity { ts_ms: u64 },
}

impl LifecycleEvent {
    pub fn ts_ms(&self) -> u64 {
        match self {
            Self::Started { ts_ms }
            | Self::TurnBegin { ts_ms }
            | Self::TurnEnd { ts_ms }
            | Self::Error { ts_ms, .. }
            | Self::Exited { ts_ms, .. }
            | Self::Killed { ts_ms, .. }
            | Self::Activity { ts_ms } => *ts_ms,
        }
    }
}

/// The persistent record a KIA leaves behind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub name: String,
    pub role: Option<String>,
    pub time_ms: u64,
    pub cause: String,
    pub exit_code: Option<i32>,
}

/// Folded agent state. `h1 list`, `h1 status`, the web endpoint and the canvas render
/// ONLY this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FoldState {
    /// No lifecycle events yet: foreign agent, state inferred from screen/log fallback.
    Inferred,
    Working,
    Idle,
    Asking,
    Errored,
    Stalled,
    /// Killed on purpose: KIA with tombstone.
    Killed(Tombstone),
    /// Exited on its own: KIA with tombstone.
    Exited(Tombstone),
    /// Wrapper died without an `exited` event (pid gone + socket closed on 2 polls).
    HostGone(Tombstone),
}

impl FoldState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Inferred => "inferred",
            Self::Working => "working",
            Self::Idle => "idle",
            Self::Asking => "asking",
            Self::Errored => "errored",
            Self::Stalled => "stalled",
            Self::Killed(_) => "kia",
            Self::Exited(_) => "kia",
            Self::HostGone(_) => "kia",
        }
    }

    pub fn is_kia(&self) -> bool {
        matches!(self, Self::Killed(_) | Self::Exited(_) | Self::HostGone(_))
    }

    pub fn tombstone(&self) -> Option<&Tombstone> {
        match self {
            Self::Killed(t) | Self::Exited(t) | Self::HostGone(t) => Some(t),
            _ => None,
        }
    }
}

/// Who the fold is about; used to build the tombstone.
#[derive(Debug, Clone)]
pub struct Subject<'a> {
    pub name: &'a str,
    pub role: Option<&'a str>,
}

/// Fold `events` into the state at `now_ms`.
///
/// `host_alive` is false when the pid is gone AND the socket stayed closed on 2 polls.
/// `asking` is the existing screen heuristic; it only refines non-terminal states.
pub fn fold(
    subject: &Subject<'_>,
    events: &[LifecycleEvent],
    now_ms: u64,
    stalled_ms: u64,
    host_alive: bool,
    asking: bool,
) -> FoldState {
    let mut turn_open = false;
    let mut last_activity: Option<u64> = None;
    let mut errored = false;
    let mut saw_lifecycle = false;

    for event in events {
        match event {
            // KIA is terminal and absorbs everything after it.
            LifecycleEvent::Exited { code, ts_ms } => {
                return FoldState::Exited(tombstone(subject, *ts_ms, "exited", *code));
            }
            LifecycleEvent::Killed { cause, ts_ms } => {
                return FoldState::Killed(tombstone(subject, *ts_ms, cause.as_str(), None));
            }
            LifecycleEvent::Started { .. }
            | LifecycleEvent::TurnBegin { .. }
            | LifecycleEvent::TurnEnd { .. }
            | LifecycleEvent::Error { .. }
            | LifecycleEvent::Activity { .. } => {
                saw_lifecycle = true;
            }
        }
        match event {
            LifecycleEvent::TurnBegin { ts_ms } => {
                turn_open = true;
                last_activity = Some(*ts_ms);
            }
            LifecycleEvent::TurnEnd { .. } => {
                turn_open = false;
                // Quiet after turn-end is idle, never stalled.
            }
            LifecycleEvent::Error { .. } => errored = true,
            LifecycleEvent::Activity { ts_ms } => {
                last_activity = Some(*ts_ms);
            }
            _ => {}
        }
    }

    if !saw_lifecycle {
        // Foreign agent: the wrapper cannot emit; state comes from screen/log fallback.
        return FoldState::Inferred;
    }

    // Wrapper died without an `exited` event: host-gone KIA, never stalled.
    if !host_alive {
        let last_ts = last_activity
            .or_else(|| events.last().map(|e| e.ts_ms()))
            .unwrap_or(now_ms);
        return FoldState::HostGone(tombstone(subject, last_ts, "host-gone", None));
    }

    let quiet_ms = now_ms.saturating_sub(last_activity.unwrap_or(0));

    if errored {
        FoldState::Errored
    } else if turn_open && quiet_ms >= stalled_ms {
        FoldState::Stalled
    } else if turn_open {
        FoldState::Working
    } else if asking {
        FoldState::Asking
    } else {
        FoldState::Idle
    }
}

fn tombstone(
    subject: &Subject<'_>,
    time_ms: u64,
    cause: &str,
    exit_code: Option<i32>,
) -> Tombstone {
    Tombstone {
        name: subject.name.to_owned(),
        role: subject.role.map(|role| role.to_owned()),
        time_ms,
        cause: cause.to_owned(),
        exit_code,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    const STALLED_MS: u64 = 8000;
    const T0: u64 = 1_000_000;

    fn sub() -> Subject<'static> {
        Subject {
            name: "w-test",
            role: Some("worker"),
        }
    }

    fn state(events: &[LifecycleEvent], now_ms: u64, host_alive: bool) -> FoldState {
        fold(&sub(), events, now_ms, STALLED_MS, host_alive, false)
    }

    #[test]
    fn exited_is_kia_at_once() {
        let events = vec![
            LifecycleEvent::Started { ts_ms: T0 },
            LifecycleEvent::TurnBegin { ts_ms: T0 + 10 },
            LifecycleEvent::Exited {
                code: Some(137),
                ts_ms: T0 + 500,
            },
        ];
        // Long after the threshold: still KIA immediately, never stalled.
        let s = state(&events, T0 + 60_000, true);
        assert!(s.is_kia());
        let t = s.tombstone().unwrap();
        assert_eq!(t.name, "w-test");
        assert_eq!(t.role.as_deref(), Some("worker"));
        assert_eq!(t.cause, "exited");
        assert_eq!(t.exit_code, Some(137));
        assert_eq!(t.time_ms, T0 + 500);
    }

    #[test]
    fn killed_is_kia_with_cause() {
        let events = vec![
            LifecycleEvent::Started { ts_ms: T0 },
            LifecycleEvent::Killed {
                cause: "timeout".into(),
                ts_ms: T0 + 100,
            },
        ];
        let s = state(&events, T0 + 90_000, true);
        assert!(s.is_kia());
        let t = s.tombstone().unwrap();
        assert_eq!(t.cause, "timeout");
        assert_eq!(t.exit_code, None);
    }

    #[test]
    fn error_is_errored() {
        let events = vec![
            LifecycleEvent::Started { ts_ms: T0 },
            LifecycleEvent::TurnBegin { ts_ms: T0 + 10 },
            LifecycleEvent::Error {
                reason: "provider 429".into(),
                ts_ms: T0 + 200,
            },
        ];
        assert_eq!(state(&events, T0 + 5_000, true), FoldState::Errored);
        // An errored agent past the threshold stays errored, not stalled.
        assert_eq!(state(&events, T0 + 60_000, true), FoldState::Errored);
    }

    #[test]
    fn turn_begin_without_end_past_threshold_is_stalled() {
        let events = vec![
            LifecycleEvent::Started { ts_ms: T0 },
            LifecycleEvent::TurnBegin { ts_ms: T0 },
        ];
        assert_eq!(state(&events, T0 + 1_000, true), FoldState::Working);
        assert_eq!(state(&events, T0 + STALLED_MS, true), FoldState::Stalled);
        assert_eq!(
            state(&events, T0 + STALLED_MS + 60_000, true),
            FoldState::Stalled
        );
    }

    #[test]
    fn quiet_after_turn_end_is_idle_never_stalled() {
        let events = vec![
            LifecycleEvent::Started { ts_ms: T0 },
            LifecycleEvent::TurnBegin { ts_ms: T0 },
            LifecycleEvent::TurnEnd { ts_ms: T0 + 3_000 },
        ];
        assert_eq!(state(&events, T0 + 4_000, true), FoldState::Idle);
        assert_eq!(state(&events, T0 + 300_000, true), FoldState::Idle);
    }

    #[test]
    fn activity_resets_the_stall_clock() {
        let events = vec![
            LifecycleEvent::TurnBegin { ts_ms: T0 },
            LifecycleEvent::Activity {
                ts_ms: T0 + STALLED_MS - 100,
            },
        ];
        assert_eq!(
            state(&events, T0 + STALLED_MS - 50, true),
            FoldState::Working
        );
        assert_eq!(
            state(&events, T0 + STALLED_MS + 100_000, true),
            FoldState::Stalled
        );
    }

    #[test]
    fn foreign_agent_is_inferred() {
        assert_eq!(state(&[], T0 + 60_000, true), FoldState::Inferred);
        assert_eq!(state(&[], T0 + 60_000, false), FoldState::Inferred);
    }

    #[test]
    fn dead_host_is_never_stalled() {
        let events = vec![
            LifecycleEvent::Started { ts_ms: T0 },
            LifecycleEvent::TurnBegin { ts_ms: T0 },
        ];
        let s = state(&events, T0 + 600_000, false);
        assert!(s.is_kia(), "host-gone must be KIA, never stalled: {s:?}");
        let t = s.tombstone().unwrap();
        assert_eq!(t.cause, "host-gone");
    }

    #[test]
    fn asking_refines_idle_and_working() {
        let events = vec![LifecycleEvent::TurnEnd { ts_ms: T0 }];
        let s = fold(&sub(), &events, T0 + 1_000, STALLED_MS, true, true);
        assert_eq!(s, FoldState::Asking);
    }
}
