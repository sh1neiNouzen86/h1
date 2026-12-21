//! Engine configuration: the off switch and the exemption rule.
//!
//! The production loop is DEFAULT ON; `--no-engine` or `H1_ENGINE=0` turns
//! it off. The command center / manager is exempt: it never gets killed by
//! the loop's unit end rules.

use std::collections::HashMap;

/// True when the engine should run: not disabled by flag or env.
/// `H1_ENGINE` set to "0" (or "false") disables; anything else enables.
pub fn engine_enabled(no_engine_flag: bool, env: &HashMap<String, String>) -> bool {
    if no_engine_flag {
        return false;
    }
    !matches!(
        env.get("H1_ENGINE").map(|s| s.as_str()),
        Some("0") | Some("false") | Some("no") | Some("off")
    )
}

/// True for units the loop must never kill: the command center and the
/// manager session.
pub fn exempt(unit_or_session: &str) -> bool {
    let lower = unit_or_session.to_lowercase();
    lower == "manager" || lower.contains("command-center") || lower.contains("command_center")
}

/// Default stall threshold in seconds (10 minutes), per the brief.
pub const DEFAULT_STALLED_SECS: u64 = 600;

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    #[test]
    fn default_on() {
        assert!(engine_enabled(false, &env(&[])));
    }

    #[test]
    fn flag_and_env_off() {
        assert!(!engine_enabled(true, &env(&[])));
        assert!(!engine_enabled(false, &env(&[("H1_ENGINE", "0")])));
        assert!(engine_enabled(false, &env(&[("H1_ENGINE", "1")])));
    }

    #[test]
    fn manager_exempt() {
        assert!(exempt("manager"));
        assert!(exempt("Command-Center"));
        assert!(!exempt("foo-1"));
    }
}
