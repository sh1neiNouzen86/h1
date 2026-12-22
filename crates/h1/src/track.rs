//! Per-session lifecycle event store for the daemon side of the fold.
//!
//! The wrapper (or agent hooks) emits one [`LifecycleEvent`] at a time over the
//! existing signal bus: `h1 signal lifecycle.<agent> --data '<event json>'`.
//! The daemon pushes each event into the session's [`Track`] and renders the
//! [`FoldState`] from `fold::fold`. Sessions with no events at all stay on the
//! screen/log heuristic and are reported as `inferred`.

use crate::fold::{FoldState, LifecycleEvent, Subject};

/// Signal-name convention carrying lifecycle events (matches the bus charset).
pub fn lifecycle_signal_name(agent: &str) -> String {
    format!("lifecycle.{agent}")
}

/// Strip the `lifecycle.` prefix; `None` when the name is not a lifecycle signal.
pub fn lifecycle_agent(name: &str) -> Option<&str> {
    name.strip_prefix("lifecycle.")
}

/// All lifecycle events seen for one session, oldest first, plus a few
/// derived bookkeeping values. Kept deliberately small: events are tiny and
/// the interesting history is bounded by the session itself.
#[derive(Debug, Default)]
pub struct Track {
    events: Vec<LifecycleEvent>,
}

impl Track {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one event. Out-of-order events are accepted; the fold sorts by
    /// nothing and simply consumes them in arrival order (wrappers emit in order).
    pub fn push(&mut self, event: LifecycleEvent) {
        self.events.push(event);
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Fold into the current state. `asking` refines non-terminal states only;
    /// `host_alive` false (pid gone + socket closed on 2 polls) yields HostGone.
    pub fn fold(
        &self,
        subject: &Subject<'_>,
        now_ms: u64,
        stalled_ms: u64,
        host_alive: bool,
        asking: bool,
    ) -> FoldState {
        crate::fold::fold(
            subject,
            &self.events,
            now_ms,
            stalled_ms,
            host_alive,
            asking,
        )
    }

    /// All recorded events, oldest first (read-only view for introspection).
    pub fn events(&self) -> &[LifecycleEvent] {
        &self.events
    }

    /// Timestamp of the most recent event, used to refresh the fold clock.
    pub fn last_ts_ms(&self) -> Option<u64> {
        self.events.last().map(LifecycleEvent::ts_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject() -> Subject<'static> {
        Subject {
            name: "w1",
            role: Some("worker"),
        }
    }

    #[test]
    fn lifecycle_name_roundtrip() {
        assert_eq!(lifecycle_signal_name("w1"), "lifecycle.w1");
        assert_eq!(lifecycle_agent("lifecycle.w1"), Some("w1"));
        assert_eq!(lifecycle_agent("build.done"), None);
    }

    #[test]
    fn empty_track_has_no_last_ts() {
        assert!(Track::new().is_empty());
        assert!(Track::new().last_ts_ms().is_none());
    }

    #[test]
    fn folded_state_from_pushed_events() {
        let mut t = Track::new();
        t.push(LifecycleEvent::TurnBegin { ts_ms: 100 });
        assert_eq!(t.last_ts_ms(), Some(100));
        let st = t.fold(&subject(), 150, 8000, true, false);
        assert_eq!(st.name(), "working");
        t.push(LifecycleEvent::TurnEnd { ts_ms: 120 });
        assert_eq!(t.fold(&subject(), 150, 8000, true, false).name(), "idle");
    }

    #[test]
    fn exited_event_is_kia_immediately() {
        let mut t = Track::new();
        t.push(LifecycleEvent::Exited {
            code: Some(0),
            ts_ms: 90,
        });
        let st = t.fold(&subject(), 10_000, 8000, true, false);
        assert!(st.is_kia());
        let tomb = st.tombstone().expect("tombstone");
        assert_eq!(tomb.name, "w1");
        assert_eq!(tomb.cause, "exited");
    }
}
