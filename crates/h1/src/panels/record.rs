//! Chat record types for the Chat tab: one beautified block per transcript record.

/// Kind of a chat record; each kind gets its own block style in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    User,
    Assistant,
    Thinking,
    ToolCall,
    ToolResult,
    Error,
    Lifecycle,
}

impl BlockKind {
    /// Stable label for wire/UI use.
    pub fn label(&self) -> &'static str {
        match self {
            BlockKind::User => "user",
            BlockKind::Assistant => "assistant",
            BlockKind::Thinking => "thinking",
            BlockKind::ToolCall => "tool_call",
            BlockKind::ToolResult => "tool_result",
            BlockKind::Error => "error",
            BlockKind::Lifecycle => "lifecycle",
        }
    }
}

/// A file pointer: path resolved against the agent's cwd, plus a line number.
pub type FilePointer = (String, u32);

/// One transcript record, ready to render as a single block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRecord {
    /// Unique id within the agent's history (used for paging).
    pub id: String,
    pub kind: BlockKind,
    /// RFC3339-ish timestamp; empty when the source has none.
    pub ts: String,
    /// Agent name / unit id.
    pub agent: String,
    /// Rendered body text (already redacted upstream).
    pub text: String,
    /// Tool-call id, when the record is a tool call or its result.
    pub tool_id: Option<String>,
    /// File pointer from tool-call args, when resolvable.
    pub file: Option<FilePointer>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_stable() {
        assert_eq!(BlockKind::ToolCall.label(), "tool_call");
        assert_eq!(BlockKind::Lifecycle.label(), "lifecycle");
    }

    #[test]
    fn record_fields_roundtrip() {
        let r = ChatRecord {
            id: "1".into(),
            kind: BlockKind::ToolCall,
            ts: "2026-12-19T00:00:00Z".into(),
            agent: "u-x".into(),
            text: "sed -n 1,20p big.rs".into(),
            tool_id: Some("tc_9".into()),
            file: Some(("src/lib.rs".into(), 42)),
        };
        assert_eq!(r.tool_id.as_deref(), Some("tc_9"));
        assert_eq!(r.file, Some(("src/lib.rs".into(), 42)));
    }

    #[test]
    fn kinds_are_distinct() {
        let all = [
            BlockKind::User,
            BlockKind::Assistant,
            BlockKind::Thinking,
            BlockKind::ToolCall,
            BlockKind::ToolResult,
            BlockKind::Error,
            BlockKind::Lifecycle,
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
