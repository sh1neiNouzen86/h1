//! How full a pi unit's context is, read from the session it writes.

use serde_json::Value;
use std::path::Path;

/// Tokens in the newest session under `dir`. Uses what the provider reported;
/// some report nothing, and then the text is counted at four bytes a token.
pub fn tokens(unit_dir: &Path) -> Option<u64> {
    // pi's own estimate, written by the extension h1 loads into it.
    if let Some(n) = std::fs::read_to_string(unit_dir.join("context.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["tokens"].as_u64())
    {
        return Some(n);
    }
    let newest = std::fs::read_dir(unit_dir.join("session"))
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .max()?;
    Some(count(&std::fs::read_to_string(newest).ok()?))
}

pub fn count(session: &str) -> u64 {
    let mut reported = 0;
    let mut bytes = 0u64;
    for line in session.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // Compaction starts the context over.
        if entry["type"] == "compaction" {
            reported = 0;
            bytes = entry["summary"].as_str().map_or(0, |s| s.len() as u64);
            continue;
        }
        let message = &entry["message"];
        if message.is_null() {
            continue;
        }
        bytes += message["content"].to_string().len() as u64;
        let usage = &message["usage"];
        let total: u64 = ["input", "output", "cacheRead", "cacheWrite"]
            .iter()
            .filter_map(|k| usage[*k].as_u64())
            .sum();
        if total > 0 {
            reported = total;
        }
    }
    if reported > 0 { reported } else { bytes / 4 }
}
