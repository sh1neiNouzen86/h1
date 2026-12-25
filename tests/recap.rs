//! Recap's job files: only unfinished units, never over an existing file.

use h1::bus::Event;
use h1::recap;
use h1::versions::Who;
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
