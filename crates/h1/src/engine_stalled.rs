//! Durable state for stalled and defeated units: the checkpoint commit and
//! the HANDOFF file a fresh unit reads (journal + handoff, not context).
//!
//! All formatting is pure so tests need no git and no disk.

use std::path::{Path, PathBuf};

/// Args of the local checkpoint commit for a stalled unit. Runs on the
/// unit's worktree only, on a NAMED non-protected branch, plain message.
/// Never pushed by the engine.
pub fn wip_checkpoint(unit: &str) -> Vec<String> {
    vec![
        "git".into(),
        "-C".into(),
        ".".into(),
        "add".into(),
        "-A".into(),
        "commit".into(),
        "--allow-empty".into(),
        "-m".into(),
        format!("wip: {unit} checkpoint"),
    ]
}

/// The durable journal a fresh unit inherits when its unit is defeated or
/// killed: objective, branch, last commit, last log lines, open question.
#[derive(Debug, Clone)]
pub struct Handoff {
    /// Objective (production) the unit worked on.
    pub objective: String,
    /// Worktree branch the unit ran on.
    pub branch: String,
    /// Last commit subject, if any.
    pub last_commit: String,
    /// Last log lines (cap at 20).
    pub log_lines: Vec<String>,
    /// The unit's open question, if it had one.
    pub open_question: String,
}

/// Render the handoff as text (pure). Log lines beyond 20 are dropped,
/// newest kept.
pub fn render_handoff(h: &Handoff) -> String {
    let start = h.log_lines.len().saturating_sub(20);
    let mut out = String::new();
    out.push_str(&format!("objective: {}\n", h.objective));
    out.push_str(&format!("branch: {}\n", h.branch));
    out.push_str(&format!("last commit: {}\n", h.last_commit));
    out.push_str("open question: ");
    out.push_str(if h.open_question.is_empty() {
        "(none)"
    } else {
        &h.open_question
    });
    out.push_str("\nlog:\n");
    for l in &h.log_lines[start..] {
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// Where the handoff for a unit lives under the engine state dir.
pub fn handoff_path(state_dir: &Path, unit: &str) -> PathBuf {
    state_dir.join("handoffs").join(format!("{unit}.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_is_plain_and_local() {
        let args = wip_checkpoint("foo-3");
        assert_eq!(args[0], "git");
        assert!(args.contains(&"wip: foo-3 checkpoint".to_string()));
        assert!(!args.iter().any(|a| a == "push"));
    }

    #[test]
    fn handoff_keeps_last_20_lines() {
        let h = Handoff {
            objective: "h1-canvas".into(),
            branch: "rts-canvas-auto".into(),
            last_commit: "be39033 Add engine core".into(),
            log_lines: (0..25).map(|i| format!("line {i}")).collect(),
            open_question: "which port?".into(),
        };
        let text = render_handoff(&h);
        assert!(text.contains("objective: h1-canvas"));
        assert!(text.contains("open question: which port?"));
        assert!(text.contains("line 24"));
        assert!(!text.contains("line 4\n")); // dropped
        assert_eq!(text.matches("line ").count(), 20);
    }

    #[test]
    fn handoff_path_under_state_dir() {
        let p = handoff_path(Path::new("/tmp/x"), "foo-1");
        assert!(p.ends_with("handoffs/foo-1.txt"));
    }
}
