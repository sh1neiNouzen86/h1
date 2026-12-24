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

#[test]
fn recap_keeps_file_names_with_spaces_commas_and_non_ascii() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recap-names");
    let _ = fs::remove_dir_all(&dir);
    let scope = dir.join("scope");
    fs::create_dir_all(&scope).unwrap();
    let store = GitVersions::new(&scope, &dir.join("state"), Vec::new()).unwrap();
    fs::write(scope.join("base.txt"), "one\n").unwrap();
    store
        .snapshot(&Who::new("alpha", 1), Paths::All, "start")
        .unwrap();
    fs::write(scope.join("a file.txt"), "a\n").unwrap();
    fs::write(scope.join("b, c.txt"), "b\n").unwrap();
    fs::write(scope.join("café.txt"), "c\n").unwrap();
    store
        .snapshot(&Who::new("alpha", 1), Paths::All, "end")
        .unwrap();
    let versions = store.log(&Who::new("", 0)).unwrap();
    let events = [event(1, "done", "alpha", "objective met")];
    let text = recap::recap(&events, &versions, &Who::new("", 0));
    assert!(
        text.contains("- Files changed: `a file.txt`, `b, c.txt`, `café.txt`"),
        "{text}"
    );
}

#[test]
fn recap_survives_a_long_why_and_weird_file_names() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recap-long-why");
    let _ = fs::remove_dir_all(&dir);
    let scope = dir.join("scope");
    fs::create_dir_all(&scope).unwrap();
    let store = GitVersions::new(&scope, &dir.join("state"), Vec::new()).unwrap();
    fs::write(scope.join("base.txt"), "one\n").unwrap();
    store
        .snapshot(&Who::new("alpha", 1), Paths::All, "start")
        .unwrap();
    fs::write(scope.join("a`b.txt"), "a\n").unwrap();
    fs::write(scope.join("c\nd.txt"), "c\n").unwrap();
    let why = "x".repeat(115);
    store
        .snapshot(&Who::new("alpha", 1), Paths::All, &why)
        .unwrap();
    let versions = store.log(&Who::new("", 0)).unwrap();
    let events = [event(1, "done", "alpha", "objective met")];
    let text = recap::recap(&events, &versions, &Who::new("", 0));
    assert!(!text.contains("Files changed: none"), "{text}");
    assert!(text.contains("(and more)"), "{text}");
    assert!(text.contains("a`b.txt"), "{text}");
    assert!(!text.contains("c\nd.txt"), "{text}");
}

#[test]
fn write_jobs_never_overwrites_an_existing_file() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recap-jobs");
    let _ = fs::remove_dir_all(&dir);
    let jobs = dir.join("jobs");
    let events = [
        event(1, "done", "alpha", "objective met"),
        event(2, "kia", "beta", "stalled"),
        event(3, "failed", "beta", "stalled; gave up after 2 tries"),
    ];
    // DIR is created, only the unfinished unit gets a file.
    let first = recap::write_jobs(&jobs, &events, &[], &Who::new("", 0)).unwrap();
    assert_eq!(first.written, [jobs.join("beta.md")]);
    assert!(first.skipped.is_empty());
    assert!(!jobs.join("alpha.md").exists());
    // An existing file is skipped and left byte for byte as it was.
    fs::write(jobs.join("beta.md"), "keep me\n").unwrap();
    let second = recap::write_jobs(&jobs, &events, &[], &Who::new("", 0)).unwrap();
    assert!(second.written.is_empty());
    assert_eq!(second.skipped, [jobs.join("beta.md")]);
    assert_eq!(
        fs::read_to_string(jobs.join("beta.md")).unwrap(),
        "keep me\n"
    );
}
