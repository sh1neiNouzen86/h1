//! Trace and Edits payloads: a per-tool-call timeline and the set of files
//! an agent touched, with git diff stats from its worktree.

use serde_json::{Value, json};

use super::record::BlockKind;

/// Trace timeline: one entry per tool call, matched to its result by tool id.
pub fn trace_json(agent: &str, cwd: &str) -> Value {
    let records = super::http::all_records(agent, cwd);
    let mut entries: Vec<Value> = Vec::new();
    for r in &records {
        if r.kind != BlockKind::ToolCall {
            continue;
        }
        let result = records
            .iter()
            .find(|o| o.kind == BlockKind::ToolResult && o.tool_id == r.tool_id);
        entries.push(json!({
            "ts": r.ts,
            "tool": r.text.split_whitespace().next().unwrap_or(""),
            "tool_id": r.tool_id,
            "file": r.file.as_ref().map(|(p, l)| json!({"path": p, "line": l})),
            "result_ts": result.map(|o| o.ts.clone()),
            "result_len": result.map(|o| o.text.len()).unwrap_or(0),
        }));
    }
    json!({"version": 1, "ok": true, "agent": agent, "entries": entries})
}

/// Edits: files referenced by read/write/edit tool calls, with `+/-` line
/// counts from `git diff --numstat` run in the agent's cwd (read-only).
pub fn edits_json(agent: &str, cwd: &str) -> Value {
    let records = super::http::all_records(agent, cwd);
    let mut files: Vec<String> = Vec::new();
    for r in &records {
        if let Some((path, _)) = &r.file {
            let rel = relative(cwd, path);
            if !files.contains(&rel) {
                files.push(rel);
            }
        }
    }
    let numstat = git_numstat(cwd);
    let entries: Vec<Value> = files
        .iter()
        .map(|f| {
            let (added, removed) = numstat
                .iter()
                .find(|(p, _, _)| p == f)
                .map(|(_, a, d)| (*a, *d))
                .unwrap_or((0, 0));
            json!({"path": f, "added": added, "removed": removed})
        })
        .collect();
    json!({"version": 1, "ok": true, "agent": agent, "files": entries})
}

/// Path relative to the agent's cwd when possible.
fn relative(cwd: &str, path: &str) -> String {
    let prefix = format!("{}/", cwd.trim_end_matches('/'));
    if let Some(rest) = path.strip_prefix(&prefix) {
        return rest.to_string();
    }
    path.to_string()
}

/// `git diff --numstat` pairs (path, added, removed); empty when git fails.
fn git_numstat(cwd: &str) -> Vec<(String, i64, i64)> {
    let out = std::process::Command::new("git")
        .args(["diff", "--numstat"])
        .current_dir(cwd)
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let a = it.next()?.parse::<i64>().ok()?;
            let d = it.next()?.parse::<i64>().ok()?;
            let p = it.next()?.to_string();
            Some((p, a, d))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_strips_cwd_prefix() {
        assert_eq!(relative("/work/x", "/work/x/src/a.rs"), "src/a.rs");
        assert_eq!(relative("/work/x", "/else/b.rs"), "/else/b.rs");
    }

    #[test]
    fn git_numstat_survives_bad_cwd() {
        assert!(git_numstat("/nonexistent-dir-xyz").is_empty());
    }
}
