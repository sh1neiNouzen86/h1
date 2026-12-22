//! Deterministic production loop runner. Drives `engine_loop::on_unit_end`
//! over a `LoopDriver` so the same code path runs in CI (fake driver, fake
//! clock) and against the real daemon later. Every decision is passed to the
//! driver with its reason, ready for the decision log and battlefield feed.

use crate::engine::{Production, UnitEnd};
use crate::engine_loop::{on_unit_end, ProdState, Step};

/// Side effects the loop needs from the outside world (spawn, wait, check,
/// log). Implementations: a scripted fake in tests, the daemon in production.
pub trait LoopDriver {
    /// Spawn unit `<prod_id>-<attempt>` (1-based attempt number).
    fn spawn(&mut self, prod_id: &str, attempt: u32);
    /// Block until the running unit ends; `None` = no unit is running yet.
    fn wait_end(&mut self, prod_id: &str) -> Option<UnitEnd>;
    /// Run the production's done-when command; true = exit 0 (condition met).
    fn run_done_check(&mut self, prod_id: &str) -> bool;
    /// Commit and kill a stalled unit's worktree locally on its branch.
    fn commit_stalled(&mut self, prod_id: &str, attempt: u32);
    /// Record a decision with its reason (ledger + decision feed).
    fn note(&mut self, prod_id: &str, action: &str, reason: &str);
}

/// Run one production to completion (done, NEEDS, or idle deadlock).
/// Returns true if the production completed.
pub fn run_production(prod: &Production, driver: &mut impl LoopDriver) -> bool {
    let mut state = ProdState::new(&prod.id);
    // Kick off the first unit; the loop only spawns after an end event.
    state.active = 1;
    driver.spawn(&prod.id, 1);
    while !state.completed && !state.needs_help {
        let Some(end) = driver.wait_end(&prod.id) else {
            // Nothing running and no end pending: capped or waiting on a slot.
            driver.note(&prod.id, "idle", "no unit running and no end event");
            break;
        };
        let check_ok = if end == UnitEnd::Done {
            driver.run_done_check(&prod.id)
        } else {
            false
        };
        match on_unit_end(&mut state, end, check_ok, prod.max_attempts, prod.max_units) {
            Step::Spawn { unit } => {
                let attempt = prod.max_attempts.saturating_sub(state.attempts);
                let _ = (unit, attempt);
                driver.spawn(&prod.id, state.attempts + 1);
                driver.note(
                    &prod.id,
                    "spawn-next",
                    format!("unit ended; spawning attempt {}", state.attempts + 1),
                );
            }
            Step::Stop => {
                driver.note(&prod.id, "complete", "done-when check passed");
                return true;
            }
            Step::Needs { reason } => {
                driver.note(&prod.id, "needs-help", &reason);
                return false;
            }
            Step::Surface { unit } => {
                driver.note(&prod.id, "surface-once", format!("{unit} is asking; never kill"));
            }
            Step::Idle => {
                driver.note(&prod.id, "idle", "waiting for a slot or already surfaced");
            }
        }
    }
    state.completed
}

/// Run productions in slot order (already sorted by priority).
pub fn run_productions(
    prods: &[Production],
    driver: &mut impl LoopDriver,
) -> Vec<(String, bool)> {
    prods
        .iter()
        .map(|p| (p.id.clone(), run_production(p, driver)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scripted driver: each entry is the end event the next wait returns.
    struct FakeDriver {
        ends: Vec<UnitEnd>,
        checks: Vec<bool>,
        log: Vec<(String, String)>,
        spawned: Vec<String>,
        stalled: Vec<u32>,
    }

    impl FakeDriver {
        fn new(ends: Vec<UnitEnd>, checks: Vec<bool>) -> Self {
            FakeDriver { ends, checks, log: Vec::new(), spawned: Vec::new(), stalled: Vec::new() }
        }
    }

    impl LoopDriver for FakeDriver {
        fn spawn(&mut self, prod_id: &str, attempt: u32) {
            self.spawned.push(format!("{prod_id}-{attempt}"));
        }
        fn wait_end(&mut self, _prod_id: &str) -> Option<UnitEnd> {
            if self.ends.is_empty() { None } else { Some(self.ends.remove(0)) }
        }
        fn run_done_check(&mut self, _prod_id: &str) -> bool {
            self.checks.first().copied().unwrap_or(false)
        }
        fn commit_stalled(&mut self, _prod_id: &str, attempt: u32) {
            self.stalled.push(attempt);
        }
        fn note(&mut self, prod_id: &str, action: &str, reason: &str) {
            self.log.push((
                format!("{prod_id}:{action}"),
                reason.to_string(),
            ));
        }
    }

    fn prod(id: &str, max_attempts: u32, max_units: u32) -> Production {
        Production {
            id: id.into(),
            done_check: "check(x)".into(),
            max_units,
            max_attempts,
            template: "t".into(),
        }
    }

    #[test]
    fn done_with_check_completes() {
        let mut d = FakeDriver::new(vec![UnitEnd::Done], vec![true]);
        assert!(run_production(&prod("p", 3, 1), &mut d));
        assert_eq!(d.spawned, vec!["p-1"]);
        assert!(d.log.iter().any(|(k, _)| k == "p:complete"));
    }

    #[test]
    fn stalled_spawns_next_unit() {
        let mut d = FakeDriver::new(vec![UnitEnd::Stalled, UnitEnd::Done], vec![false, true]);
        assert!(run_production(&prod("p", 3, 1), &mut d));
        assert_eq!(d.spawned, vec!["p-1", "p-2"]);
    }

    #[test]
    fn attempts_exhausted_needs_help() {
        let mut d = FakeDriver::new(
            vec![UnitEnd::Errored, UnitEnd::Errored, UnitEnd::Errored],
            vec![],
        );
        assert!(!run_production(&prod("p", 3, 1), &mut d));
        assert!(d.log.iter().any(|(k, _)| k == "p:needs-help"));
    }

    #[test]
    fn asking_surfaces_once_never_kills() {
        let mut d = FakeDriver::new(vec![UnitEnd::Asking, UnitEnd::Asking], vec![]);
        run_production(&prod("p", 3, 1), &mut d);
        let surfaces: Vec<_> = d.log.iter().filter(|(k, _)| k == "p:surface-once").collect();
        assert_eq!(surfaces.len(), 1);
        assert!(d.stalled.is_empty());
    }
}