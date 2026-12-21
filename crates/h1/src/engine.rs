//! H1 production engine: pure decision core.
//!
//! A production is a flat set of anonymous units run by a loop with no human
//! in it. This module holds the data model and the PURE decision function
//! `next_action`; spawning, waiting and logging live in higher layers.

/// A declared production run from a plan node.
#[derive(Debug, Clone)]
pub struct Production {
    /// Generated production id, e.g. `foo-prod-3`.
    pub id: String,
    /// Shell command; exit 0 means the done-when condition is met.
    pub done_check: String,
    /// Max concurrent units for this production.
    pub max_units: u32,
    /// Max units spawned before the production gives up with a NEEDS.
    pub max_attempts: u32,
    /// Brief template handed to every unit.
    pub template: String,
}

/// How a spawned unit ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitEnd {
    /// The unit emitted its LAB-DONE marker.
    Done,
    /// The unit went idle/stalled past the threshold.
    Stalled,
    /// The provider errored (truncated response, 429, overloaded, ...).
    Errored,
    /// The unit asked the manager something and is waiting.
    Asking,
    /// Still working: neither ended nor stalled yet.
    Working,
}

/// What the loop should do after a unit ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Done-when is met: tombstone the production.
    Complete,
    /// Spawn the next unit (on the next house if the end was Errored).
    SpawnNext,
    /// Surface the question once to the manager; never kill, never loop.
    SurfaceOnce,
    /// Attempts exhausted: record a NEEDS in the ledger, stop spawning.
    NeedsHelp,
    /// Unit still working: wait for it to end.
    Wait,
}

/// Pure decision: given how a unit ended, how many attempts were spent,
/// whether the done-when check passed, and the attempt budget, decide the
/// loop's next action.
pub fn next_action(end: UnitEnd, attempts: u32, check_ok: bool, max: u32) -> Action {
    if attempts >= max {
        return Action::NeedsHelp;
    }
    match end {
        UnitEnd::Done => {
            if check_ok {
                Action::Complete
            } else {
                Action::SpawnNext
            }
        }
        UnitEnd::Stalled => Action::SpawnNext,
        UnitEnd::Errored => Action::SpawnNext,
        UnitEnd::Asking => Action::SurfaceOnce,
        UnitEnd::Working => Action::Wait,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_with_check_ok_completes() {
        assert_eq!(next_action(UnitEnd::Done, 1, true, 5), Action::Complete);
    }

    #[test]
    fn done_without_check_ok_spawns_next() {
        assert_eq!(next_action(UnitEnd::Done, 1, false, 5), Action::SpawnNext);
    }

    #[test]
    fn stalled_spawns_next() {
        assert_eq!(
            next_action(UnitEnd::Stalled, 1, false, 5),
            Action::SpawnNext
        );
    }

    #[test]
    fn errored_spawns_next_on_next_house() {
        assert_eq!(
            next_action(UnitEnd::Errored, 1, false, 5),
            Action::SpawnNext
        );
    }

    #[test]
    fn asking_surfaces_once() {
        assert_eq!(
            next_action(UnitEnd::Asking, 1, false, 5),
            Action::SurfaceOnce
        );
    }

    #[test]
    fn attempts_at_max_needs_help() {
        assert_eq!(next_action(UnitEnd::Done, 5, true, 5), Action::NeedsHelp);
        assert_eq!(
            next_action(UnitEnd::Stalled, 9, false, 5),
            Action::NeedsHelp
        );
    }
}
