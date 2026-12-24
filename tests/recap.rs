//! Recap over a real version store: how each unit ended comes from the
//! saved events, what it changed and its last version from the store.

use h1::bus::Event;
use h1::recap;
use h1::versions::{GitVersions, Paths, Versions, Who};
use std::fs;
use std::path::PathBuf;

fn event(seq: u64, kind: &str, pane: &str, detail: &str) -> Event {
    Event {
        seq,
        at_ms: seq * 1000,
        kind: kind.into(),
        pane: pane.into(),
        detail: detail.into(),
    }
}

#[test]
fn recap_over_a_real_store() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recap-store");
    let _ = fs::remove_dir_all(&dir);
    let scope = dir.join("scope");
    fs::create_dir_all(&scope).unwrap();
    let store = GitVersions::new(&scope, &dir.join("state"), Vec::new()).unwrap();

    fs::write(scope.join("a.txt"), "one\n").unwrap();
    store
        .snapshot(&Who::new("alpha", 1), Paths::All, "start")
        .unwrap();
    fs::write(scope.join("a.txt"), "two\n").unwrap();
    fs::write(scope.join("b.txt"), "new\n").unwrap();
    let end = store
        .snapshot(&Who::new("alpha", 1), Paths::All, "end")
        .unwrap();
    let versions = store.log(&Who::new("", 0)).unwrap();

    let events = [
        event(1, "done", "alpha", "objective met"),
        event(2, "kia", "beta", "stalled"),
        event(3, "failed", "beta", "stalled; gave up after 2 tries"),
    ];
    let text = recap::recap(&events, &versions, &Who::new("", 0));
    assert!(text.contains("## alpha"), "{text}");
    assert!(text.contains("- Ending: done — objective met"), "{text}");
    assert!(text.contains("- Files changed: `a.txt`, `b.txt`"), "{text}");
    assert!(text.contains(&format!("- Last version: `{end}`")), "{text}");
    let unfinished = text.split("## Not finished").nth(1).unwrap();
    assert!(
        unfinished.contains("- beta: failed — stalled; gave up after 2 tries"),
        "{text}"
    );
    assert!(!unfinished.contains("alpha"), "{text}");
    // Same records, same text.
    assert_eq!(text, recap::recap(&events, &versions, &Who::new("", 0)));
}
