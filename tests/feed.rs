//! What the canvas's feed shows of the units' sessions.

use h1::client::{Client, Info, info_file};
use serde_json::json;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn a_secret_cut_off_by_the_feed_is_still_masked() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("feed-secret");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t.bp"), "").unwrap();
    let secret = "made-up-0123456789abcdefghijklmnopqrstuvwxyz";
    let h1 = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env("H1_SCOPE", &dir)
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0")
            .env("MADE_UP_API_TOKEN", secret)
            .output()
            .unwrap()
    };
    let up = h1(&["run", "idle", "--", "sleep", "60"]);
    assert!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let state = std::fs::read_dir(dir.join("home/scopes"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| info_file(p).exists())
        .unwrap();
    // The secret straddles both cuts: 140 for a tool call, 900 for words.
    let session = state.join("units/w-1.1/session");
    std::fs::create_dir_all(&session).unwrap();
    let line = json!({"timestamp": "2026-12-24T10:00:00Z", "message": {"role": "assistant",
    "content": [
        {"type": "text", "text": format!("{} {secret}", "a".repeat(875))},
        {"type": "toolCall", "name": "bash",
         "arguments": {"command": format!("{} {secret}", "b".repeat(110))}},
    ]}});
    std::fs::write(session.join("s.jsonl"), format!("{line}\n")).unwrap();
    let info: Info =
        serde_json::from_str(&std::fs::read_to_string(info_file(&state)).unwrap()).unwrap();
    let feed = Client::from_info(info).call("feed", json!({})).unwrap();
    h1(&["down"]);
    assert_eq!(feed["entries"].as_array().unwrap().len(), 2, "{feed}");
    assert!(!feed.to_string().contains("made-up-0123"), "{feed}");
}
