//! The run manifest: the contract between `h1` (writer) and the readers
//! (external UIs). SHARED CONTRACT, JSON, version 1.
//!
//! Location: `<base>/graphs/<run>.json`, where `<base>` is the unscoped session
//! base (`$H1_DIR`, else Windows
//! `%LOCALAPPDATA%\h1\sessions`, else `$XDG_RUNTIME_DIR` / `$TMPDIR` / system temp +
//! `h1`). Scoped session dirs live under `<base>/scopes/<hash>`; manifests stay
//! at the base. Readers must tolerate unknown fields and a missing file; writers write
//! atomically (temp file + rename). The manifest never contains secrets or expanded `${env.*}`.
//!
//! ```json
//! { "version": 1, "run": "default-1762500000-ab12", "team": "default",
//!   "source": "/abs/team.bp", "root": "commander", "created_ms": 1762500000000,
//!   "trace_dir": "/home/u/.h1/runs/default-1762500000-ab12/trace",
//!   "nodes": [ { "name": "commander", "harness": "commander", "role": "commander", "parent": null,
//!                "requested_model": "system-one", "model": "anthropic/claude-sonnet-5-5",
//!                "model_label": "sonnet",
//!                "pick": { "via": "system-one", "rule": "R3", "reason": "strict constraints", "degraded_level": 0 },
//!                "tools": ["fs"] } ],
//!   "edges": [ { "from": "commander", "to": "builder", "kind": "parent" } ] }
//! ```
//! `name` is the h1 session name (the `-n` value, prefix included); `harness` is the
//! Battleplan label. `edges[].from/to` are session names. `via` is `system-one` | `fallback` | `pinned`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub run: String,
    pub team: String,
    pub source: String,
    pub root: String,
    pub created_ms: u64,
    #[serde(default)]
    pub trace_dir: Option<String>,
    /// Most tokens the run may use (`defaults.max_tokens` or `--max-tokens`); `h1 guard --run` enforces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub harness: String,
    pub role: String,
    pub parent: Option<String>,
    /// `system-one` or the pinned catalog label.
    pub requested_model: String,
    /// Concrete `provider/id` the lab was opened with.
    pub model: String,
    pub model_label: String,
    pub pick: PickInfo,
    #[serde(default)]
    pub tools: Vec<String>,
    /// Env NAMES whose values came from a vault for this node (names only, never values).
    #[serde(default)]
    pub vault_env: Vec<String>,
    /// Paths this node may edit (globs relative to the repository root); `h1 audit` checks them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
    /// Acceptance command for `h1 audit --accept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_when: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickInfo {
    pub via: String,
    #[serde(default)]
    pub rule: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub degraded_level: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeKind {
    Parent,
    Member,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
}

/// Same rule as h1's unscoped `session_dir_base`, plus `/graphs`.
pub fn dir() -> PathBuf {
    use std::env;
    let non_empty = |name: &str| env::var_os(name).filter(|v| !v.is_empty());
    let base = if let Some(p) = non_empty("H1_DIR") {
        PathBuf::from(p)
    } else if cfg!(windows) && non_empty("LOCALAPPDATA").is_some() {
        PathBuf::from(non_empty("LOCALAPPDATA").unwrap())
            .join("h1")
            .join("sessions")
    } else {
        non_empty("XDG_RUNTIME_DIR")
            .or_else(|| non_empty("TMPDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(env::temp_dir)
            .join("h1")
    };
    base.join("graphs")
}

pub fn path_for(run: &str) -> PathBuf {
    dir().join(format!("{run}.json"))
}

impl Manifest {
    /// Atomic write (temp file in the same directory, then rename). Creates the directory.
    pub fn write(&self) -> Result<PathBuf> {
        let path = path_for(&self.run);
        let parent = path.parent().context("manifest path has no parent")?;
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        let tmp = parent.join(format!(".{}.tmp", self.run));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("rename to {}", path.display()))?;
        Ok(path)
    }

    pub fn read(path: &Path) -> Result<Manifest> {
        let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
    }

    /// Every readable manifest in [`dir`], oldest first. Unreadable files are skipped.
    pub fn list() -> Vec<Manifest> {
        let mut found: Vec<Manifest> = std::fs::read_dir(dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| Manifest::read(&e.path()).ok())
            .collect();
        found.sort_by_key(|m| m.created_ms);
        found
    }

    pub fn remove(run: &str) -> Result<()> {
        for path in [path_for(run), events_path_for(run)] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
            }
        }
        Ok(())
    }
}

/// Most events kept per run; the oldest are dropped first.
pub const MAX_EVENTS: usize = 500;

/// One thing that happened to a node during a run: it finished, was renewed, was given up on.
/// Kept in `<run>.events.jsonl` beside the manifest (one JSON object per line, the file extension
/// is not `.json`, so [`Manifest::list`] never mistakes it for a manifest).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEvent {
    pub at_ms: u64,
    pub node: String,
    pub kind: String,
    pub detail: String,
}

pub fn events_path_for(run: &str) -> PathBuf {
    dir().join(format!("{run}.events.jsonl"))
}

/// Every readable event of a run, oldest first. A missing file or a damaged line is skipped.
pub fn read_events(run: &str) -> Vec<RunEvent> {
    std::fs::read_to_string(events_path_for(run))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Adds one event to a run's record (atomic rewrite, newest [`MAX_EVENTS`] kept).
pub fn append_event(run: &str, event: RunEvent) -> Result<()> {
    let mut events = read_events(run);
    events.push(event);
    let excess = events.len().saturating_sub(MAX_EVENTS);
    events.drain(..excess);
    let path = events_path_for(run);
    let parent = path.parent().context("events path has no parent")?;
    std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let mut text = String::new();
    for event in &events {
        text.push_str(&serde_json::to_string(event)?);
        text.push('\n');
    }
    let tmp = parent.join(format!(".{run}.events.tmp"));
    std::fs::write(&tmp, text).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}

/// The run that declares a node with this session name, newest run first, if any.
pub fn run_of_node(node: &str) -> Option<String> {
    Manifest::list()
        .into_iter()
        .rev()
        .find(|m| m.nodes.iter().any(|n| n.name == node))
        .map(|m| m.run)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_append_cap_and_removal() {
        let home = tempfile::tempdir().unwrap();
        // SAFETY: this module has one test that sets H1_DIR; the value is private to the process.
        unsafe { std::env::set_var("H1_DIR", home.path()) };
        let event = |n: usize| RunEvent {
            at_ms: n as u64,
            node: "w".into(),
            kind: "renewed".into(),
            detail: format!("attempt {n}"),
        };
        assert!(read_events("r1").is_empty());
        for n in 0..MAX_EVENTS + 3 {
            append_event("r1", event(n)).unwrap();
        }
        let kept = read_events("r1");
        assert_eq!((kept.len(), kept[0].at_ms), (MAX_EVENTS, 3));
        assert!(
            Manifest::list().is_empty(),
            "events must not look like a manifest"
        );
        Manifest::remove("r1").unwrap();
        assert!(read_events("r1").is_empty());
    }
}
