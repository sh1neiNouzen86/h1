//! History over a real version store: the timeline merges the saved
//! events with the stored versions, each version once, oldest first.

use h1::bus::Event;
use h1::history;
use h1::versions::{GitVersions, Paths, Versions, Who};
use std::fs;
use std::path::PathBuf;

fn event(seq: u64, at_ms: u64, kind: &str, pane: &str, detail: &str) -> Event {
    Event {
        seq,
        at_ms,
        kind: kind.into(),
        pane: pane.into(),
        detail: detail.into(),
    }
}

#[test]
fn history_merges_events_and_a_real_store() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("history-merge");
    let _ = fs::remove_dir_all(&dir);
    let scope = dir.join("scope");
    fs::create_dir_all(&scope).unwrap();
    let store = GitVersions::new(&scope, &dir.join("state"), Vec::new()).unwrap();

    fs::write(scope.join("a.txt"), "one\n").unwrap();
    let start = store
        .snapshot(&Who::new("u", 1), Paths::All, "start")
        .unwrap();
    fs::write(scope.join("a.txt"), "two\n").unwrap();
    let edit = store
        .snapshot(&Who::new("u", 1), Paths::All, "tool edit: a.txt")
        .unwrap();
    let versions = store.log(&Who::new("", 0)).unwrap();
    assert_eq!(versions.len(), 2);

    // The daemon's version event for the second version, a tokens event,
    // and no event at all for the first version (aged out of the ring).
    let at = |id: &h1::versions::VersionId| {
        versions.iter().find(|v| &v.id == id).unwrap().time as u64 * 1000
    };
    let events = [
        event(1, at(&start).saturating_sub(500), "spawned", "u", "pi"),
        event(
            2,
            at(&edit),
            "version",
            "u",
            &format!("{edit} tool edit: a.txt"),
        ),
        event(3, at(&edit) + 100, "tokens", "u", "1234"),
        event(4, at(&edit) + 200, "exited", "u", "done"),
    ];
    let entries = history::merge(&events, &versions, &Who::new("", 0));
    let texts: Vec<&str> = entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "spawned u pi".to_string(),
            format!("version {start} u/1 start"),
            format!("version {edit} u/1 tool edit: a.txt: a.txt"),
            "exited u done".to_string(),
        ]
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
    );
    assert!(entries.windows(2).all(|w| w[0].at_ms <= w[1].at_ms));

    // A unit filter that matches nothing leaves an empty timeline.
    assert!(history::merge(&events, &versions, &Who::new("v", 0)).is_empty());
}
