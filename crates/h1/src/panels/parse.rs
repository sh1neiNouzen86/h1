//! Transcript line parsers: claude JSONL and pi session JSONL to ChatRecords.
//! Text is redacted on the way in; every block keeps its tool id / file pointer.

use serde_json::Value;

use super::record::{BlockKind, ChatRecord, FilePointer};
use super::redact::redact;

fn txt(parts: &Value) -> String {
    match parts {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// File pointer from a tool call's args (read/edit/write style), line 1 when unknown.
pub fn file_ptr(name: &str, args: &Value) -> Option<FilePointer> {
    if !matches!(
        name,
        "read" | "edit" | "write" | "Read" | "Edit" | "Write" | "apply_patch"
    ) {
        return None;
    }
    for key in ["path", "file_path", "filePath", "file"] {
        if let Some(p) = args
            .get(key)
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        {
            return Some((p.to_string(), 1));
        }
    }
    None
}

fn mk(
    id: &str,
    kind: BlockKind,
    ts: &str,
    agent: &str,
    text: String,
    tool_id: Option<String>,
    file: Option<FilePointer>,
) -> ChatRecord {
    ChatRecord {
        id: id.to_string(),
        kind,
        ts: ts.to_string(),
        agent: agent.to_string(),
        text: redact(&text),
        tool_id,
        file,
    }
}

/// Parse one claude transcript JSONL line into zero or more records.
pub fn claude_records(agent: &str, base_id: &str, line: &str) -> Vec<ChatRecord> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let kind_of_type = match v.get("type").and_then(Value::as_str) {
        Some("assistant") => BlockKind::Assistant,
        Some("user") => BlockKind::User,
        _ => return Vec::new(),
    };
    let ts = v.get("timestamp").and_then(Value::as_str).unwrap_or("");
    let mid = v
        .get("message")
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .unwrap_or(base_id);
    let content = v.get("message").and_then(|m| m.get("content"));
    let mut out = Vec::new();
    match content {
        Some(Value::Array(items)) => {
            for (n, item) in items.iter().enumerate() {
                let t = item.get("type").and_then(Value::as_str).unwrap_or("");
                let id = format!("{mid}-{n}");
                match t {
                    "text" => out.push(mk(
                        &id,
                        kind_of_type,
                        ts,
                        agent,
                        item["text"].as_str().unwrap_or("").into(),
                        None,
                        None,
                    )),
                    "thinking" => out.push(mk(
                        &id,
                        BlockKind::Thinking,
                        ts,
                        agent,
                        item.get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into(),
                        None,
                        None,
                    )),
                    "tool_use" => {
                        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                        let args = item.get("input").cloned().unwrap_or(Value::Null);
                        out.push(mk(
                            &id,
                            BlockKind::ToolCall,
                            ts,
                            agent,
                            format!("{name} {args}"),
                            item.get("id").and_then(Value::as_str).map(String::from),
                            file_ptr(name, &args),
                        ));
                    }
                    "tool_result" => {
                        out.push(mk(
                            &id,
                            BlockKind::ToolResult,
                            ts,
                            agent,
                            txt(item.get("content").unwrap_or(&Value::Null)),
                            item.get("tool_use_id")
                                .and_then(Value::as_str)
                                .map(String::from),
                            None,
                        ));
                    }
                    _ => {}
                }
            }
        }
        Some(Value::String(s)) if kind_of_type == BlockKind::User => {
            out.push(mk(
                base_id,
                BlockKind::User,
                ts,
                agent,
                s.clone(),
                None,
                None,
            ));
        }
        _ => {}
    }
    out
}

/// Parse one pi session JSONL line into zero or more records.
pub fn pi_records(agent: &str, base_id: &str, line: &str) -> Vec<ChatRecord> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    let id = v.get("id").and_then(Value::as_str).unwrap_or(base_id);
    let ts = v.get("timestamp").and_then(Value::as_str).unwrap_or("");
    match ty {
        "message" => {
            let Some(m) = v.get("message") else {
                return Vec::new();
            };
            let role = m.get("role").and_then(Value::as_str).unwrap_or("");
            let mut out = Vec::new();
            if role == "toolResult" {
                let tid = m.get("toolCallId").and_then(Value::as_str);
                let _tool = m.get("toolName").and_then(Value::as_str);
                out.push(mk(
                    id,
                    BlockKind::ToolResult,
                    ts,
                    agent,
                    txt(m.get("content").unwrap_or(&Value::Null)),
                    tid.map(String::from),
                    None,
                ));
                return out;
            }
            if let Some(Value::Array(items)) = m.get("content") {
                for (n, item) in items.iter().enumerate() {
                    let t = item.get("type").and_then(Value::as_str).unwrap_or("");
                    let cid = format!("{id}-{n}");
                    match t {
                        "text" => {
                            let kind = if role == "user" {
                                BlockKind::User
                            } else {
                                BlockKind::Assistant
                            };
                            out.push(mk(
                                &cid,
                                kind,
                                ts,
                                agent,
                                item["text"].as_str().unwrap_or("").into(),
                                None,
                                None,
                            ));
                        }
                        "thinking" => out.push(mk(
                            &cid,
                            BlockKind::Thinking,
                            ts,
                            agent,
                            item.get("thinking")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .into(),
                            None,
                            None,
                        )),
                        "toolCall" => {
                            let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                            let args = item.get("arguments").cloned().unwrap_or(Value::Null);
                            out.push(mk(
                                &cid,
                                BlockKind::ToolCall,
                                ts,
                                agent,
                                format!("{name} {args}"),
                                item.get("id").and_then(Value::as_str).map(String::from),
                                file_ptr(name, &args),
                            ));
                        }
                        _ => {}
                    }
                }
            } else if let Some(s) = m
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                out.push(mk(id, BlockKind::User, ts, agent, s.into(), None, None));
            }
            out
        }
        "session" | "model_change" | "thinking_level_change" | "compaction" => {
            vec![mk(
                id,
                BlockKind::Lifecycle,
                ts,
                agent,
                ty.into(),
                None,
                None,
            )]
        }
        _ => Vec::new(),
    }
}
