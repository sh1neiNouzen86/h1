//! One reader for agent session files (jsonl), shared by the callers that
//! each used to pick the fields they needed out of the raw JSON: health
//! (token counts), recall (assistant words and tool calls) and the app's
//! chat view. Two dialects occur: pi writes `{"type":"message",...}`
//! with `toolCall`/`toolResult` blocks and camelCase usage; Claude Code
//! writes `{"type":"assistant"|"user",...}` with `tool_use`/
//! `tool_result` blocks and snake_case usage. Both become the same events.
//! Nothing here rewires those callers yet.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// One typed thing that happened in a session, in file order. A single
/// message line can yield several: its words, then its tool calls and
/// results, then the usage the provider reported for it.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Message {
        role: String,
        /// Text blocks joined with newlines; thinking blocks are left out,
        /// as every current caller leaves them out.
        text: String,
        timestamp: Option<String>,
        /// Length of the raw content JSON, for callers that estimate
        /// tokens from bytes when no usage was reported.
        content_bytes: usize,
    },
    ToolCall {
        id: Option<String>,
        name: String,
        arguments: Value,
        timestamp: Option<String>,
    },
    ToolResult {
        /// The call this answers, when the dialect names it.
        id: Option<String>,
        name: Option<String>,
        is_error: bool,
        text: String,
        timestamp: Option<String>,
    },
    Usage(Usage),
    Compaction {
        summary: String,
        tokens_before: Option<u64>,
        timestamp: Option<String>,
    },
    /// A line with no message in it: a session header, a model change,
    /// or (`kind == "invalid"`) a line that is not JSON at all.
    Other {
        kind: String,
        timestamp: Option<String>,
    },
}

/// Tokens one message cost, as the provider reported them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// pi's own `totalTokens`, when present.
    pub reported_total: Option<u64>,
}

impl Usage {
    pub fn total(&self) -> u64 {
        match self.reported_total {
            Some(total) if total > 0 => total,
            _ => self.input + self.output + self.cache_read + self.cache_write,
        }
    }

    fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// Every event in a whole session file's text. Blank lines are skipped.
pub fn parse(text: &str) -> Vec<Event> {
    text.lines().flat_map(parse_line).collect()
}

/// Read and parse one session file.
pub fn read(path: &Path) -> std::io::Result<Vec<Event>> {
    Ok(parse(&std::fs::read_to_string(path)?))
}

/// The newest `.jsonl` file in `dir` (a unit's `session` folder, say),
/// by modification time, ties broken by file name.
pub fn newest(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .max_by_key(|path| {
            let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
            (modified, path.clone())
        })
}

/// Events of the newest session file in `dir`, if there is one.
pub fn read_newest(dir: &Path) -> Option<Vec<Event>> {
    read(&newest(dir)?).ok()
}

/// `2026-12-23T10:40:39.614Z` as seconds since 1970, for callers that
/// sort or age entries; the events themselves keep the raw stamp.
pub fn timestamp_seconds(stamp: &str) -> Option<i64> {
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

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn usage_of(usage: &Value) -> Usage {
    let get = |keys: [&str; 2]| {
        keys.iter()
            .find_map(|key| usage[*key].as_u64())
            .unwrap_or(0)
    };
    Usage {
        input: get(["input", "input_tokens"]),
        output: get(["output", "output_tokens"]),
        cache_read: get(["cacheRead", "cache_read_input_tokens"]),
        cache_write: get(["cacheWrite", "cache_creation_input_tokens"]),
        reported_total: usage["totalTokens"].as_u64(),
    }
}

fn owned(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// The events in one session line; empty for a blank line.
pub fn parse_line(line: &str) -> Vec<Event> {
    if line.trim().is_empty() {
        return Vec::new();
    }
    let Ok(entry) = serde_json::from_str::<Value>(line) else {
        return vec![Event::Other {
            kind: "invalid".to_owned(),
            timestamp: None,
        }];
    };
    let timestamp = owned(&entry["timestamp"]);
    if entry["type"] == "compaction" {
        return vec![Event::Compaction {
            summary: entry["summary"].as_str().unwrap_or_default().to_owned(),
            tokens_before: entry["tokensBefore"]
                .as_u64()
                .or_else(|| entry["tokens_before"].as_u64()),
            timestamp,
        }];
    }
    let message = &entry["message"];
    if message.is_null() {
        return vec![Event::Other {
            kind: entry["type"].as_str().unwrap_or("unknown").to_owned(),
            timestamp,
        }];
    }
    let role = message["role"].as_str().unwrap_or_default().to_owned();
    let content = &message["content"];
    // pi gives a tool result its own message role.
    if role == "toolResult" {
        return vec![Event::ToolResult {
            id: owned(&message["toolCallId"]),
            name: owned(&message["toolName"]),
            is_error: message["isError"].as_bool().unwrap_or(false),
            text: text_of(content),
            timestamp,
        }];
    }
    let mut texts = Vec::new();
    let mut calls = Vec::new();
    let mut results = Vec::new();
    match content {
        Value::String(text) => texts.push(text.clone()),
        Value::Array(blocks) => {
            for block in blocks {
                match block["type"].as_str() {
                    Some("text") => {
                        if let Some(text) = block["text"].as_str() {
                            texts.push(text.to_owned());
                        }
                    }
                    Some("toolCall" | "tool_use") => calls.push(Event::ToolCall {
                        id: owned(&block["id"]),
                        name: block["name"].as_str().unwrap_or("tool").to_owned(),
                        arguments: if block["arguments"].is_object() {
                            block["arguments"].clone()
                        } else {
                            block["input"].clone()
                        },
                        timestamp: timestamp.clone(),
                    }),
                    // Claude Code folds the result into a user message.
                    Some("tool_result") => results.push(Event::ToolResult {
                        id: owned(&block["tool_use_id"]),
                        name: None,
                        is_error: block["is_error"].as_bool().unwrap_or(false),
                        text: text_of(&block["content"]),
                        timestamp: timestamp.clone(),
                    }),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    let text = texts.join("\n");
    let mut events = Vec::new();
    if !text.is_empty() || (calls.is_empty() && results.is_empty()) {
        events.push(Event::Message {
            role,
            text,
            timestamp,
            content_bytes: content.to_string().len(),
        });
    }
    events.extend(calls);
    events.extend(results);
    let usage = usage_of(&message["usage"]);
    if !usage.is_empty() {
        events.push(Event::Usage(usage));
    }
    events
}
