//! Pure HTTP-facing logic for the panels endpoints: query parsing, agent
//! resolution, and JSON payloads for chat / trace / edits. No I/O here;
//! web.rs calls these and writes the bytes.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::record::ChatRecord;

/// Why a panels request cannot be served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelsError {
    /// Unknown agent name: 404.
    NotFound,
    /// Malformed query parameter: 400.
    BadParam(&'static str),
}

impl std::fmt::Display for PanelsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PanelsError::NotFound => write!(f, "no such agent"),
            PanelsError::BadParam(what) => write!(f, "bad param: {what}"),
        }
    }
}

impl PanelsError {
    pub fn status(&self) -> &'static str {
        match self {
            PanelsError::NotFound => "404 Not Found",
            PanelsError::BadParam(_) => "400 Bad Request",
        }
    }
    pub fn body(&self) -> String {
        match self {
            PanelsError::NotFound => json!({"ok": false, "error": "no such agent"}).to_string(),
            PanelsError::BadParam(what) => json!({"ok": false, "error": what}).to_string(),
        }
    }
}

/// Parse the query string of /v1/chat?agent=&before=&limit=.
pub fn chat_query(query: Option<&str>) -> Result<ChatQuery, PanelsError> {
    let mut agent = None;
    let mut before = None;
    let mut limit = 50usize;
    if let Some(q) = query {
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            match k {
                "agent" => agent = Some(v.to_string()),
                "before" => {
                    before = Some(
                        v.parse::<usize>()
                            .map_err(|_| PanelsError::BadParam("bad before"))?,
                    )
                }
                "limit" => {
                    limit = v
                        .parse::<usize>()
                        .map_err(|_| PanelsError::BadParam("bad limit"))?;
                    if !(1..=500).contains(&limit) {
                        return Err(PanelsError::BadParam("limit out of range"));
                    }
                }
                _ => {}
            }
        }
    }
    let agent = agent
        .filter(|a| !a.is_empty())
        .ok_or(PanelsError::BadParam("agent required"))?;
    Ok(ChatQuery {
        agent,
        before,
        limit,
    })
}

/// Parsed /v1/chat query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatQuery {
    pub agent: String,
    /// Exclusive index bound; records with index < before are eligible (newest last).
    pub before: Option<usize>,
    pub limit: usize,
}

/// The agent's working directory, from the session registry; None = unknown agent.
pub fn agent_cwd(agent: &str) -> Option<String> {
    crate::session::entries()
        .into_iter()
        .find(|e| e.name == agent)
        .and_then(|e| e.cwd)
}

/// Transcript files for an agent: claude jsonl plus pi session jsonl, sorted by path.
pub fn transcript_paths(cwd: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = &home {
        let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".claude"));
        out.extend(h1_tokens::claude_transcripts(&claude_dir, cwd, 0));
        let dash_cwd = pi_dir_name(cwd);
        let pi_dir = home
            .join(".pi")
            .join("agent")
            .join("sessions")
            .join(&dash_cwd);
        if let Ok(entries) = std::fs::read_dir(&pi_dir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect();
            files.sort();
            out.extend(files);
        }
    }
    out.sort();
    out
}

/// Parse every transcript into records (newest last), redaction included.
pub fn all_records(agent: &str, cwd: &str) -> Vec<ChatRecord> {
    let mut out = Vec::new();
    for (i, path) in transcript_paths(cwd).iter().enumerate() {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        for (n, line) in content.lines().enumerate() {
            let base = format!("{}-{}", path.display(), n);
            let claude = super::parse::claude_records(agent, &base, line);
            let pi = super::parse::pi_records(agent, &base, line);
            out.extend(claude);
            out.extend(pi);
            let _ = i;
        }
    }
    out
}

/// JSON payload for /v1/chat (paged, newest last).
pub fn chat_json(agent: &str, q: &ChatQuery) -> Result<String, PanelsError> {
    let cwd = agent_cwd(agent).ok_or(PanelsError::NotFound)?;
    let records = all_records(agent, &cwd);
    let end = q.before.unwrap_or(records.len()).min(records.len());
    let start = end.saturating_sub(q.limit);
    let page: Vec<Value> = records[start..end].iter().map(record_json).collect();
    Ok(json!({
        "version": 1,
        "ok": true,
        "agent": agent,
        "records": page,
        "next_before": if start > 0 { Some(start) } else { None },
        "total": records.len(),
    })
    .to_string())
}

/// Pi's session-directory name for a cwd: trim the leading '/', map every
/// non-alphanumeric to '-', wrap with '--' on both ends (verified against
/// real ~/.pi/agent/sessions entries).
pub fn pi_dir_name(cwd: &str) -> String {
    let inner: String = cwd
        .trim_start_matches('/')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("--{inner}--")
}

fn record_json(r: &ChatRecord) -> Value {
    json!({
        "id": r.id,
        "kind": r.kind.label(),
        "ts": r.ts,
        "agent": r.agent,
        "text": r.text,
        "tool_id": r.tool_id,
        "file": r.file.as_ref().map(|(p, l)| json!({"path": p, "line": l})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_query() {
        let q = chat_query(Some("agent=u-1&before=100&limit=25")).unwrap();
        assert_eq!(q.agent, "u-1");
        assert_eq!(q.before, Some(100));
        assert_eq!(q.limit, 25);
    }

    #[test]
    fn rejects_bad_queries() {
        assert!(chat_query(None).is_err());
        assert!(chat_query(Some("agent=")).is_err());
        assert!(chat_query(Some("agent=a&limit=99999")).is_err());
        assert!(chat_query(Some("agent=a&before=zz")).is_err());
    }

    #[test]
    fn errors_map_to_status() {
        assert_eq!(PanelsError::NotFound.status(), "404 Not Found");
        assert_eq!(PanelsError::BadParam("x").status(), "400 Bad Request");
    }

    #[test]
    fn dash_cwd_matches_pi_dir_naming() {
        assert_eq!(pi_dir_name("/home/x/Projects/y"), "--home-x-Projects-y--");
        assert_eq!(pi_dir_name("/home/shin"), "--home-shin--");
    }
}
