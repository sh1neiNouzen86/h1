//! Which scope a command belongs to, and where that scope keeps its state.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// `H1_SCOPE`, then the parent agent's scope, then the git top level, then the
/// current folder.
pub fn find(cwd: &Path) -> PathBuf {
    for name in ["H1_SCOPE", "H1_PARENT_SCOPE"] {
        if let Some(v) = std::env::var_os(name).filter(|v| !v.is_empty()) {
            return PathBuf::from(v);
        }
    }
    top(cwd)
}

/// The git top level holding `folder`, or the folder itself.
pub fn top(folder: &Path) -> PathBuf {
    folder
        .ancestors()
        .find(|d| d.join(".git").exists())
        .unwrap_or(folder)
        .to_path_buf()
}

pub fn home() -> PathBuf {
    home_by(|n| std::env::var_os(n).map(PathBuf::from))
        // A caller with no HOME still gets the same folder as everyone else.
        .unwrap_or_else(|| PathBuf::from(crate::env::account().0).join(".local/state/h1"))
}

/// The H1 folder that `vars` names, if they name one.
pub fn home_in(vars: &crate::env::Vars) -> Option<PathBuf> {
    home_by(|n| vars.get(n).map(PathBuf::from))
}

fn home_by(get: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let var = |n: &str| get(n).filter(|v| !v.as_os_str().is_empty());
    var("H1_HOME")
        .or_else(|| var("XDG_STATE_HOME").map(|p| p.join("h1")))
        .or_else(|| var("LOCALAPPDATA").map(|p| p.join("h1")))
        .or_else(|| var("HOME").map(|p| p.join(".local/state/h1")))
}

/// How long H1's own background processes stay with nothing running before
/// they stop: `H1_IDLE` in seconds, a minute unless set, 0 to stay for good.
pub fn idle_limit() -> Option<Duration> {
    let seconds = std::env::var("H1_IDLE")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(60);
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// FNV-1a: a short name that stays the same from one build to the next.
pub fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

/// One folder per scope, named for the scope so it can be found by eye.
pub fn state_dir(scope: &Path) -> PathBuf {
    let hash = fnv(scope.as_os_str().as_encoded_bytes());
    let name = scope
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into());
    home().join("scopes").join(format!("{name}-{hash:016x}"))
}
