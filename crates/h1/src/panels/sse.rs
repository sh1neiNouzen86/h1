//! SSE log tailing for the Logs panel: redacted lines from one agent's
//! transcript, newest file first. Pure selection logic lives here; the
//! HTTP plumbing (writing to the socket, polling loop) lives in web.rs.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::redact::redact;

/// Transcript files for an agent, newest first. `agent` is a filter matched
/// against any path component; empty means "all". Handles both layouts:
/// claude `projects/<dir>/sessions/*.jsonl` and pi `sessions/<dir>/*.jsonl`.
pub fn transcript_files(root: &Path, agent: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, u8)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 2 {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push((p, depth + 1));
                } else if p.extension().and_then(|x| x.to_str()) == Some("jsonl") {
                    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                    let path = p.to_string_lossy();
                    if agent.is_empty() || path.contains(agent) || stem.contains(agent) {
                        out.push(p);
                    }
                }
            }
        }
    }
    // newest first: mtime descending, unparseable treated as ancient
    out.sort_by_key(|a| std::cmp::Reverse(mtime(a)));
    out
}

fn mtime(p: &Path) -> SystemTime {
    p.metadata()
        .and_then(|m| m.modified())
        .unwrap_or(UNIX_EPOCH)
}

/// Read the last `max` lines of a transcript, redacted and SSE-encoded.
/// Returns (body, next_offset). Offset tracking lets the next poll skip
/// already-sent bytes.
pub fn tail_sse(path: &Path, offset: u64, max: usize) -> (String, u64) {
    let Ok(data) = std::fs::read(path) else {
        return (String::new(), offset);
    };
    if data.len() <= offset as usize {
        return (String::new(), offset);
    }
    let slice = &data[offset as usize..];
    let decoded = String::from_utf8_lossy(slice);
    let lines: Vec<&str> = decoded.lines().collect();
    let start = lines.len().saturating_sub(max);
    let mut body = String::new();
    for l in &lines[start..] {
        let text = redact(l);
        if !text.is_empty() {
            body.push_str(&format!("data: {text}\n\n"));
        }
    }
    (body, data.len() as u64)
}

/// Heartbeat line keeps the connection alive and the client clock synced.
pub fn heartbeat() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("event: ping\ndata: {ms}\n\n")
}

/// One SSE event carrying a JSON payload (used by trace/edits push).
pub fn event(name: &str, json: &str) -> String {
    format!("event: {name}\ndata: {json}\n\n")
}

/// Poll interval for the tail loop.
pub const POLL: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_returns_only_new_bytes() {
        let dir = std::env::temp_dir().join("h1_sse_t");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.jsonl");
        std::fs::write(&p, "line one\n").unwrap();
        let (body, off) = tail_sse(&p, 0, 10);
        assert!(body.contains("line one"));
        assert!(off > 0);
        let (body2, _) = tail_sse(&p, off, 10);
        assert!(body2.is_empty());
        std::fs::write(&p, "line one\nline two\n").unwrap();
        let (body3, _) = tail_sse(&p, off, 10);
        assert!(body3.contains("line two"));
    }

    #[test]
    fn tail_respects_max() {
        let dir = std::env::temp_dir().join("h1_sse_max");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m.jsonl");
        std::fs::write(&p, "alpha\nbravo\ncharlie\ndelta\necho\n").unwrap();
        let (body, _) = tail_sse(&p, 0, 2);
        assert!(body.contains("delta"));
        assert!(body.contains("echo"));
        assert!(!body.contains("alpha"));
    }

    #[test]
    fn heartbeat_is_sse() {
        assert!(heartbeat().starts_with("event: ping"));
        assert!(event("trace", "{\"x\":1}").contains("event: trace"));
    }
}
