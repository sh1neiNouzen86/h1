//! What the agents said and ran, read from their session files for the canvas.
//! Parsing follows app/src/chat.rs.

use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Only the end of a session file is read.
const TAIL: u64 = 256 * 1024;
/// Entries kept of one unit, and sent to the page at once.
const KEEP: usize = 150;
const SHOWN: usize = 400;

/// `2026-12-23T10:40:39.614Z` as seconds since 1970.
fn seconds(stamp: &str) -> Option<i64> {
    let n = |from: usize, to: usize| stamp.get(from..to)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, min, s) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // Days from a calendar date, with the year starting in March.
    let y = if m <= 2 { y - 1 } else { y };
    let of_era = y.rem_euclid(400);
    let of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days =
        y.div_euclid(400) * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + s)
}

fn short(text: &str, most: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The entries in the lines of a pi or Claude Code session. Secrets are
/// masked before anything is cut: half a secret would pass a later mask.
fn parse(who: &str, lines: &str, secrets: &[String]) -> Vec<Value> {
    let hide = |text: &str| {
        secrets
            .iter()
            .filter(|s| !s.is_empty())
            .fold(text.to_owned(), |t, s| t.replace(s.as_str(), "<secret>"))
    };
    let mut out = Vec::new();
    for line in lines.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let role = v["message"]["role"].as_str().unwrap_or_default();
        if role != "assistant" && role != "user" {
            continue;
        }
        let Some(at) = v["timestamp"].as_str().and_then(seconds) else {
            continue;
        };
        let mut put = |text: String, tool: bool| {
            if !text.is_empty() {
                out.push(json!({
                    "who": who, "at": at, "text": text, "tool": tool, "to_it": role == "user",
                }));
            }
        };
        match &v["message"]["content"] {
            Value::String(text) => put(short(&hide(text), 900), false),
            Value::Array(blocks) => {
                for b in blocks {
                    match b["type"].as_str() {
                        Some("text") => put(
                            short(&hide(b["text"].as_str().unwrap_or_default()), 900),
                            false,
                        ),
                        Some("toolCall" | "tool_use") => {
                            let given = if b["arguments"].is_object() {
                                &b["arguments"]
                            } else {
                                &b["input"]
                            };
                            let what = ["command", "path", "file_path", "pattern"]
                                .iter()
                                .find_map(|k| given[*k].as_str())
                                .unwrap_or_default();
                            let what = hide(what);
                            let what = what.lines().next().unwrap_or_default();
                            let name = b["name"].as_str().unwrap_or("tool");
                            put(short(&format!("{name}  {what}"), 140), true);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out.drain(..out.len().saturating_sub(KEEP));
    out
}

fn sessions(dir: &Path, depth: u8, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth > 0 {
            sessions(&entry.path(), depth - 1, found);
        } else if kind.is_file() && entry.path().extension().is_some_and(|e| e == "jsonl") {
            found.push(entry.path());
        }
    }
}

fn tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(TAIL)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes).ok()?;
    // A cut first line does not parse and is skipped.
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The newest entries of every unit under `units`, oldest first.
pub fn read(units: &Path, secrets: &[String]) -> Vec<Value> {
    let mut out = Vec::new();
    for unit in std::fs::read_dir(units).into_iter().flatten().flatten() {
        // Folders are `name.try`.
        let folder = unit.file_name().to_string_lossy().into_owned();
        let Some((who, _)) = folder.rsplit_once('.') else {
            continue;
        };
        let mut files = Vec::new();
        sessions(&unit.path().join("session"), 3, &mut files);
        for file in files {
            if let Some(lines) = tail(&file) {
                out.extend(parse(who, &lines, secrets));
            }
        }
    }
    out.sort_by_key(|e| e["at"].as_i64());
    out.drain(..out.len().saturating_sub(SHOWN));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_tool_calls_are_read_per_unit() {
        let root = std::env::temp_dir().join(format!("h1-feed-{}", std::process::id()));
        let session = root.join("scout-1.1/session/x");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(
            session.join("a.jsonl"),
            concat!(
                r#"{"timestamp":"2026-12-24T10:00:00Z","message":{"role":"assistant","content":[{"type":"text","text":"hello"},{"type":"toolCall","name":"bash","arguments":{"command":"ls\nrm"}}]}}"#,
                "\nnot json\n"
            ),
        )
        .unwrap();
        let out = read(&root, &[]);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["who"], "scout-1");
        assert_eq!(out[0]["text"], "hello");
        assert_eq!(out[1]["tool"], true);
        assert_eq!(out[1]["text"], "bash  ls");
    }
}
