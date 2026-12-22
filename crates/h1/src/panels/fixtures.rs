//! Synthetic transcript fixtures (never real transcripts) and parser tests.

use super::parse::{claude_records, pi_records};
use super::record::BlockKind;

#[test]
fn claude_user_string_and_tool_use() {
    let lines = [
        r#"{"type":"user","message":{"content":"fix the bug"},"timestamp":"2026-12-19T00:00:00Z"}"#,
        r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"ok"},{"type":"tool_use","id":"tu1","name":"Read","input":{"path":"src/lib.rs"}}]},"timestamp":"2026-12-19T00:00:01Z"}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","content":"file body"}]},"timestamp":"2026-12-19T00:00:02Z"}"#,
    ];
    let recs: Vec<_> = lines
        .iter()
        .flat_map(|l| claude_records("u-1", "b", l))
        .collect();
    assert_eq!(recs.len(), 4);
    assert_eq!(recs[0].kind, BlockKind::User);
    assert_eq!(recs[0].text, "fix the bug");
    assert_eq!(recs[2].kind, BlockKind::ToolCall);
    assert_eq!(recs[2].tool_id.as_deref(), Some("tu1"));
    assert_eq!(recs[2].file, Some(("src/lib.rs".to_string(), 1)));
    assert_eq!(recs[3].kind, BlockKind::ToolResult);
    assert_eq!(recs[3].tool_id.as_deref(), Some("tu1"));
}

#[test]
fn claude_thinking_and_secrets_redacted() {
    let line = r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"thinking","thinking":"use key sk-ABCDEFGHIJKLMNOPQRSTUVWXYZ here"}]},"timestamp":"2026-12-19T00:00:00Z"}"#;
    let recs = claude_records("u-1", "b", line);
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].kind, BlockKind::Thinking);
    assert!(!recs[0].text.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ"));
    assert!(recs[0].text.contains("[redacted-key]"));
}

#[test]
fn pi_message_and_lifecycle() {
    let lines = [
        r#"{"type":"session","id":"s1","timestamp":"2026-12-19T00:00:00Z"}"#,
        r#"{"type":"model_change","id":"mc1","timestamp":"2026-12-19T00:00:01Z"}"#,
        r#"{"type":"message","id":"p1","timestamp":"2026-12-19T00:00:02Z","message":{"role":"user","content":[{"type":"text","text":"hello"}]}}"#,
        r#"{"type":"message","id":"p2","timestamp":"2026-12-19T00:00:03Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"tc1","name":"bash","arguments":{"command":"ls"}}]}}"#,
        r#"{"type":"message","id":"p3","timestamp":"2026-12-19T00:00:04Z","message":{"role":"toolResult","toolCallId":"tc1","toolName":"bash","content":[{"type":"text","text":"out"}]}}"#,
    ];
    let recs: Vec<_> = lines
        .iter()
        .flat_map(|l| pi_records("u-2", "b", l))
        .collect();
    assert_eq!(recs.len(), 5);
    assert_eq!(recs[0].kind, BlockKind::Lifecycle);
    assert_eq!(recs[0].text, "session");
    assert_eq!(recs[2].kind, BlockKind::User);
    assert_eq!(recs[3].kind, BlockKind::ToolCall);
    assert_eq!(recs[3].tool_id.as_deref(), Some("tc1"));
    assert_eq!(recs[4].kind, BlockKind::ToolResult);
    assert_eq!(recs[4].tool_id.as_deref(), Some("tc1"));
}

#[test]
fn junk_lines_produce_nothing() {
    assert!(claude_records("a", "b", "not json").is_empty());
    assert!(claude_records("a", "b", r#"{"type":"summary"}"#).is_empty());
    assert!(pi_records("a", "b", "").is_empty());
    assert!(pi_records("a", "b", r#"{"type":"unknown"}"#).is_empty());
}

#[test]
fn file_ptr_only_for_file_tools() {
    let v = serde_json::json!({"path": "a.rs"});
    assert!(super::parse::file_ptr("read", &v).is_some());
    assert!(super::parse::file_ptr("bash", &v).is_none());
}
