//! Engine decision log: every loop decision is recorded with its reason and
//! shown on the battlefield decision feed.
//!
//! Pure formatting + append-only file; the daemon layer writes it to its
//! state dir, the battlefield reads the tail.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use crate::engine::Action;

/// One logged decision with the reason that produced it.
#[derive(Debug, Clone)]
pub struct Decision {
    /// Production id this decision belongs to.
    pub production: String,
    /// Unit name (or `-` when the decision is not unit-specific).
    pub unit: String,
    /// The action the loop decided on.
    pub action: Action,
    /// Human-readable reason, e.g. "unit stalled past 10m".
    pub reason: String,
}

impl Decision {
    /// One-line feed entry: `production unit ACTION reason`.
    pub fn line(&self) -> String {
        format!(
            "{} {} {} {}",
            self.production,
            self.unit,
            action_tag(self.action),
            self.reason
        )
    }
}

/// Short uppercase tag for the battlefield feed.
pub fn action_tag(a: Action) -> &'static str {
    match a {
        Action::Complete => "COMPLETE",
        Action::SpawnNext => "SPAWN-NEXT",
        Action::SurfaceOnce => "SURFACE",
        Action::NeedsHelp => "NEEDS",
        Action::Wait => "WAIT",
    }
}

/// Append every decision to a newline-delimited log file, one line each.
/// Creates the file if needed. Returns true when the log was written.
pub fn append_decisions(path: &Path, decisions: &[Decision]) -> bool {
    if decisions.is_empty() {
        return true;
    }
    let mut file = match OpenOptions::new().create(true).append(true).open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    for d in decisions {
        if file.write_all(d.line().as_bytes()).is_err() {
            return false;
        }
        if file.write_all(b"\n").is_err() {
            return false;
        }
    }
    true
}

/// Read the last `n` decision lines (tail), newest last. Missing file -> empty.
pub fn tail_decisions(path: &Path, n: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    if lines.len() > n {
        lines = lines[lines.len() - n..].to_vec();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_round_trip() {
        let dir = std::env::temp_dir().join("h1-engine-log-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("decisions.log");
        let decisions = vec![
            Decision {
                production: "foo".into(),
                unit: "foo-1".into(),
                action: Action::SpawnNext,
                reason: "stalled past 10m".into(),
            },
            Decision {
                production: "foo".into(),
                unit: "foo-2".into(),
                action: Action::Complete,
                reason: "done marker + check ok".into(),
            },
        ];
        assert!(append_decisions(&path, &decisions));
        let tail = tail_decisions(&path, 5);
        assert_eq!(tail.len(), 2);
        assert!(tail[0].starts_with("foo foo-1 SPAWN-NEXT"));
        assert!(tail[1].contains("COMPLETE"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_tails_empty() {
        assert!(tail_decisions(std::path::Path::new("/nonexistent/x.log"), 3).is_empty());
    }
}
