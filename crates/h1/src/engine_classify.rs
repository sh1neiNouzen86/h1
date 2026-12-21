//! Unit end classification: turn raw unit observations into a `UnitEnd`.
//!
//! Pure function over (quiet time, screen text, log tail). Deterministic
//! regex rules first; the stalled threshold reuses the map.rs convention
//! (quiet time past the threshold counts as stalled). w-signal's classify()
//! drops in later; until then these rules are the whole truth.

use crate::engine::UnitEnd;

/// Screen/log patterns that mean the unit errored on its provider.
pub const ERROR_PATTERNS: &[&str] = &[
    "Muse failed",
    "Response was truncated",
    "429",
    "overloaded",
    "rate limit",
    "quota exceeded",
];

/// Marker that ends a unit for good (no respawn of that unit).
pub const DONE_MARKER: &str = "LAB-DONE";

/// Marker that a unit is asking the manager something.
pub const NEEDS_MARKER: &str = "NEEDS:";

/// Classify a unit's end from its last observations.
///
/// `quiet_secs` is seconds since the unit last produced output;
/// `stalled_secs` is the threshold past which quiet means stalled.
pub fn classify(quiet_secs: u64, stalled_secs: u64, screen: &str, log_tail: &str) -> UnitEnd {
    let text = format!("{screen}\n{log_tail}");
    // Done marker wins outright: stop the unit, run the check.
    if text.contains(DONE_MARKER) {
        return UnitEnd::Done;
    }
    // Unanswered question: surface once, never kill.
    if text.contains(NEEDS_MARKER) && !text.contains("NEEDS-ACK") {
        return UnitEnd::Asking;
    }
    // Provider error: next unit on the next answering house.
    if ERROR_PATTERNS.iter().any(|p| text.contains(p)) {
        return UnitEnd::Errored;
    }
    // Quiet past the threshold: stalled -> commit + kill + next unit.
    if quiet_secs >= stalled_secs {
        return UnitEnd::Stalled;
    }
    // Still working.
    UnitEnd::Working
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_marker_wins() {
        assert_eq!(classify(0, 600, "LAB-DONE T1 ok", ""), UnitEnd::Done);
    }

    #[test]
    fn provider_errors_map_to_errored() {
        assert_eq!(classify(0, 600, "", "Muse failed: 500"), UnitEnd::Errored);
        assert_eq!(
            classify(0, 600, "", "HTTP 429 too many requests"),
            UnitEnd::Errored
        );
    }

    #[test]
    fn quiet_past_threshold_is_stalled() {
        assert_eq!(classify(601, 600, "thinking...", ""), UnitEnd::Stalled);
        assert_eq!(classify(10, 600, "thinking...", ""), UnitEnd::Working);
    }

    #[test]
    fn needs_marker_surfaces() {
        assert_eq!(
            classify(5, 600, "T2 NEEDS: which port?", ""),
            UnitEnd::Asking
        );
    }
}
