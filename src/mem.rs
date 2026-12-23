//! Memory held by the daemon and everything it hosts (Linux only).

use crate::mux::Mux;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Proportional set size in KiB, so shared pages are counted once overall.
fn pss(pid: u32) -> u64 {
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap_or_default();
    text.lines()
        .find_map(|l| l.strip_prefix("Pss:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn children() -> HashMap<u32, Vec<u32>> {
    let mut out: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        // The command name is in brackets and may hold spaces.
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse().ok());
        if let Some(parent) = parent {
            out.entry(parent).or_default().push(pid);
        }
    }
    out
}

pub fn report(mux: &Mux, mcp: &[u32], acp: &[u32]) -> Value {
    let children = children();
    let tree = |root: u32| {
        let mut left = vec![root];
        let mut kib = 0;
        while let Some(pid) = left.pop() {
            kib += pss(pid);
            left.extend(children.get(&pid).into_iter().flatten());
        }
        kib
    };
    let mut kinds: HashMap<&str, (u64, u64)> = HashMap::new();
    for pane in mux.panes.iter().filter(|p| p.alive()) {
        let Some(pid) = pane.pid else { continue };
        let entry = kinds.entry(pane.tag.kind.as_str()).or_default();
        entry.0 += 1;
        entry.1 += tree(pid);
    }
    // Processes without a pane: shared MCP servers and shared agent processes.
    for (kind, pids) in [("mcp", mcp), ("acp", acp)] {
        if !pids.is_empty() {
            let entry = kinds.entry(kind).or_default();
            entry.0 += pids.len() as u64;
            entry.1 += pids.iter().map(|pid| tree(*pid)).sum::<u64>();
        }
    }
    let daemon = pss(std::process::id());
    let total = daemon + kinds.values().map(|(_, k)| k).sum::<u64>();
    let kinds: Vec<Value> = kinds
        .iter()
        .map(|(k, (n, kib))| json!({ "kind": k, "count": n, "kib": kib }))
        .collect();
    json!({ "daemon_kib": daemon, "kinds": kinds, "total_kib": total })
}
