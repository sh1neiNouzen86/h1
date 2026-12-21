//! RTS unit model: roles, health = token budget, and the fixed decision
//! table (PLAN v3 "UNIT MODEL"). H1 answers every unit event itself with a
//! tiny rule-based table; no LLM in the loop.

/// RTS unit type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Short tasks, goes base <-> objective.
    Worker,
    /// Bigger generated task, works far from base on its own.
    Warrior,
    /// Recon / observation unit.
    Scout,
}

/// Unit health bucket from the token budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// hp > 50.
    Healthy,
    /// hp <= 50: compact once, unit stays.
    Injured,
    /// hp <= 10 or budget hit: defeat, handoff, respawn.
    Defeated,
}

/// Health as percent: `100 * (1 - tokens_used / budget)`, clamped to 0..=100.
pub fn hp(tokens_used: u64, budget: u64) -> u32 {
    if budget == 0 {
        return 0;
    }
    if tokens_used >= budget {
        return 0;
    }
    (100 * (budget - tokens_used) / budget) as u32
}

/// Which health bucket an hp value falls in.
pub fn health_of(hp: u32) -> Health {
    if hp <= 10 {
        Health::Defeated
    } else if hp <= 50 {
        Health::Injured
    } else {
        Health::Healthy
    }
}

/// An event captured from a unit (started, output, error, token use, ...).
#[derive(Debug, Clone)]
pub enum UnitEvent {
    /// Unit started.
    Started,
    /// A turn began.
    TurnBegin,
    /// Turn ended with the LAB-DONE marker.
    TurnEnd { done: bool },
    /// Ordinary output.
    Output,
    /// Provider error (error, 429, refusal).
    Error,
    /// Process exited.
    Exited,
    /// H1 killed the process.
    Killed,
    /// Token use delta; new total is `tokens_used`.
    TokenUse { tokens_used: u64 },
    /// Commit or diff growth observed.
    DiffChange,
    /// No event, commit or diff growth for `quiet_secs`.
    Idle { quiet_secs: u64 },
    /// Unit asked something (NEEDS to Kyle).
    Asking,
}

/// What H1 decides to do about an event (decision table, fixed order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// KIA: unit is gone; respawn unless the objective is already done.
    Kia { respawn: bool },
    /// Provider error: record, retry on the next answering house.
    NextHouse,
    /// Injured: compact once (unit stays).
    Compact,
    /// Defeated: terminate, write HANDOFF, spawn a fresh unit for it.
    Defeat,
    /// Turn-end + LAB-DONE: run the objective's done-check.
    RunCheck,
    /// Check met: objective complete, tombstone.
    CompleteObjective,
    /// Check not met: give the same role the next task.
    NextTask,
    /// Stuck past threshold: commit worktree on its branch, kill, respawn.
    CommitKillRespawn,
    /// Asking: surface once to Kyle, never kill.
    SurfaceOnce,
    /// Free slot: spawn a unit of this role in a house under cap.
    SpawnRole { role: Role },
    /// Nothing to do this event.
    Wait,
}

/// Per-house stuck thresholds in seconds (20 min qwen4, 10 min muse).
pub fn stuck_threshold_secs(house: &str) -> u64 {
    if house == "muse" { 600 } else { 1200 }
}

/// Answer one unit event through the fixed decision table:
/// alive? errored? hurt? done? stuck? asking? next?
///
/// `compacted` says whether this unit already had its one compaction.
pub fn decide(event: &UnitEvent, hp: u32, compacted: bool, house: &str) -> Decision {
    // 1. Alive?
    match event {
        UnitEvent::Exited | UnitEvent::Killed => {
            return Decision::Kia { respawn: true };
        }
        _ => {}
    }
    // 2. Errored?
    if matches!(event, UnitEvent::Error) {
        return Decision::NextHouse;
    }
    // 3. Hurt?
    match health_of(hp) {
        Health::Defeated => return Decision::Defeat,
        Health::Injured if !compacted => return Decision::Compact,
        _ => {}
    }
    // 4. Done?
    if let UnitEvent::TurnEnd { done: true } = event {
        return Decision::RunCheck;
    }
    // 5. Stuck?
    if let UnitEvent::Idle { quiet_secs } = event
        && *quiet_secs >= stuck_threshold_secs(house)
    {
        return Decision::CommitKillRespawn;
    }
    // 6. Asking?
    if matches!(event, UnitEvent::Asking) {
        return Decision::SurfaceOnce;
    }
    // 7. Otherwise: wait (the spawn pass runs separately).
    Decision::Wait
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hp_from_token_budget() {
        assert_eq!(hp(0, 1000), 100);
        assert_eq!(hp(500, 1000), 50);
        assert_eq!(hp(1000, 1000), 0);
        assert_eq!(hp(5000, 1000), 0);
        assert_eq!(hp(0, 0), 0);
        assert_eq!(health_of(hp(500, 1000)), Health::Injured);
        assert_eq!(health_of(hp(950, 1000)), Health::Defeated);
        assert_eq!(health_of(hp(100, 1000)), Health::Healthy);
    }

    #[test]
    fn table_order_alive_errored_hurt() {
        // Exited wins over everything (KIA).
        assert_eq!(
            decide(&UnitEvent::Exited, 100, false, "qwen4"),
            Decision::Kia { respawn: true }
        );
        // Error -> next house.
        assert_eq!(
            decide(&UnitEvent::Error, 100, false, "qwen4"),
            Decision::NextHouse
        );
        // Hurt: injured compacts once, defeated hands off.
        assert_eq!(
            decide(&UnitEvent::Output, 40, false, "qwen4"),
            Decision::Compact
        );
        assert_eq!(
            decide(&UnitEvent::Output, 40, true, "qwen4"),
            Decision::Wait
        );
        assert_eq!(
            decide(&UnitEvent::Output, 5, false, "qwen4"),
            Decision::Defeat
        );
    }

    #[test]
    fn done_stuck_asking() {
        assert_eq!(
            decide(&UnitEvent::TurnEnd { done: true }, 100, false, "qwen4"),
            Decision::RunCheck
        );
        // Stuck: qwen4 20 min, muse 10 min.
        assert_eq!(
            decide(&UnitEvent::Idle { quiet_secs: 1200 }, 100, false, "qwen4"),
            Decision::CommitKillRespawn
        );
        assert_eq!(
            decide(&UnitEvent::Idle { quiet_secs: 600 }, 100, false, "muse"),
            Decision::CommitKillRespawn
        );
        assert_eq!(
            decide(&UnitEvent::Idle { quiet_secs: 599 }, 100, false, "qwen4"),
            Decision::Wait
        );
        assert_eq!(
            decide(&UnitEvent::Asking, 100, false, "qwen4"),
            Decision::SurfaceOnce
        );
    }
}
