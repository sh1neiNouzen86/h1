//! Production loop state machine (pure core, fake-clock friendly).
//!
//! Tracks one production's attempts, active units, whether a question was
//! already surfaced, and whether it finished or gave up. The daemon layer
//! feeds unit end events in and executes the returned step; tests feed
//! scripted events with no clock or IO.

use crate::engine::{Action, UnitEnd, next_action};

/// Mutable state of one production inside the loop.
#[derive(Debug, Clone)]
pub struct ProdState {
    /// Production id.
    pub prod_id: String,
    /// Units spawned so far (attempts spent).
    pub attempts: u32,
    /// Units currently running.
    pub active: u32,
    /// True once the asking question was surfaced (surface exactly once).
    pub surfaced: bool,
    /// True when the done-when check passed and the production is complete.
    pub completed: bool,
    /// True when attempts are exhausted and a NEEDS was recorded.
    pub needs_help: bool,
}

impl ProdState {
    /// New production state with nothing spawned yet.
    pub fn new(prod_id: &str) -> Self {
        ProdState {
            prod_id: prod_id.to_string(),
            attempts: 0,
            active: 0,
            surfaced: false,
            completed: false,
            needs_help: false,
        }
    }
}

/// What the loop must execute after a unit ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Spawn unit `<prod>-<n>` where n = attempts (1-based).
    Spawn { unit: String },
    /// The production finished: tombstone it.
    Stop,
    /// Record a NEEDS in the ledger: attempts exhausted.
    Needs { reason: String },
    /// Surface the unit's question to the manager (once only).
    Surface { unit: String },
    /// Nothing to do (e.g. cap reached, already surfaced).
    Idle,
}

/// Apply a unit end event to the production state and decide the step.
/// `check_ok` is the done-when check result after a Done end; `max` is the
/// production's attempt budget; `max_units` caps concurrent units.
pub fn on_unit_end(
    state: &mut ProdState,
    end: UnitEnd,
    check_ok: bool,
    max: u32,
    max_units: u32,
) -> Step {
    if state.completed || state.needs_help {
        return Step::Idle;
    }
    state.attempts += 1;
    state.active = state.active.saturating_sub(1);
    match next_action(end, state.attempts, check_ok, max) {
        Action::Complete => {
            state.completed = true;
            Step::Stop
        }
        Action::NeedsHelp => {
            state.needs_help = true;
            Step::Needs {
                reason: format!("attempts exhausted after {} units", state.attempts),
            }
        }
        Action::SurfaceOnce => {
            if state.surfaced {
                Step::Idle
            } else {
                state.surfaced = true;
                Step::Surface {
                    unit: format!("{}-{}", state.prod_id, state.attempts),
                }
            }
        }
        Action::Wait => Step::Idle,
        Action::SpawnNext => {
            if state.active >= max_units {
                // Concurrency cap: wait for a slot, try again when one frees.
                Step::Idle
            } else {
                state.active += 1;
                Step::Spawn {
                    unit: format!("{}-{}", state.prod_id, state.attempts + 1),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_spawns_until_check_passes() {
        let mut s = ProdState::new("foo");
        let step = on_unit_end(&mut s, UnitEnd::Done, false, 10, 1);
        assert_eq!(
            step,
            Step::Spawn {
                unit: "foo-2".into()
            }
        );
        let step = on_unit_end(&mut s, UnitEnd::Done, true, 10, 1);
        assert_eq!(step, Step::Stop);
        assert!(s.completed);
    }

    #[test]
    fn max_attempts_needs_help() {
        let mut s = ProdState::new("foo");
        // First end: attempt 1, budget 2 -> spawn next.
        on_unit_end(&mut s, UnitEnd::Stalled, false, 2, 1);
        // Second end: attempt 2 exhausts the budget -> NEEDS.
        let step = on_unit_end(&mut s, UnitEnd::Stalled, false, 2, 1);
        match step {
            Step::Needs { reason } => assert!(reason.contains("2 units")),
            other => panic!("expected Needs, got {:?}", other),
        }
        // Further events do nothing.
        assert_eq!(
            on_unit_end(&mut s, UnitEnd::Stalled, false, 2, 1),
            Step::Idle
        );
    }

    #[test]
    fn asking_surfaces_only_once() {
        let mut s = ProdState::new("foo");
        assert_eq!(
            on_unit_end(&mut s, UnitEnd::Asking, false, 5, 1),
            Step::Surface {
                unit: "foo-1".into()
            }
        );
        assert_eq!(
            on_unit_end(&mut s, UnitEnd::Asking, false, 5, 1),
            Step::Idle
        );
    }

    #[test]
    fn concurrency_cap_holds_spawns() {
        let mut s = ProdState::new("foo");
        s.active = 2; // the ended unit plus one other running; max_units = 1
        // Cap reached: hold the spawn until a slot frees.
        assert_eq!(
            on_unit_end(&mut s, UnitEnd::Errored, false, 5, 1),
            Step::Idle
        );
        // Slot freed: spawn proceeds.
        s.active = 0;
        assert_eq!(
            on_unit_end(&mut s, UnitEnd::Errored, false, 5, 1),
            Step::Spawn {
                unit: "foo-3".into()
            }
        );
    }

    #[test]
    fn stalled_and_errored_spawn_next() {
        let mut s = ProdState::new("foo");
        on_unit_end(&mut s, UnitEnd::Stalled, false, 5, 1);
        on_unit_end(&mut s, UnitEnd::Errored, false, 5, 1);
        assert_eq!(s.attempts, 2);
        assert!(!s.completed && !s.needs_help);
    }
}
