//! A `jobs` folder: a file dropped in is a job, with no one prompting.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn files_become_jobs_while_the_run_is_going_and_are_done_once() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("jobs-folder");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("inbox")).unwrap();
    // Each job writes the brief it was given under its own name, then is done.
    let bp = r#"house "h" { run = ["sh", "-c", "printf '%s\n' \"$1\" >> \"seen-$H1_UNIT\"; h1 done; sleep 60", "x"] }
        production "w" { houses = ["h"] brief = "common words for ${unit}" jobs = "inbox" }"#;
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    std::fs::write(dir.join("inbox/first.md"), "the first task\n").unwrap();
    std::fs::write(dir.join("inbox/.hidden.md"), "not a job\n").unwrap();
    std::fs::write(dir.join("inbox/notes.txt"), "not a job\n").unwrap();
    let h1 = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env("H1_SCOPE", &dir)
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let done = |unit: &str| {
        h1(&["status"])
            .lines()
            .any(|l| l.starts_with(unit) && l.contains(" done "))
    };
    let wait = |unit: &str| {
        let end = Instant::now() + Duration::from_secs(30);
        while !done(unit) {
            assert!(
                Instant::now() < end,
                "never done: {unit}\n{}",
                h1(&["status"])
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let seen = |unit: &str| std::fs::read_to_string(dir.join(format!("seen-{unit}"))).unwrap();

    h1(&["up", "t.bp"]);
    wait("w-first");
    assert!(seen("w-first").contains("common words for w-first\n\nthe first task"));

    // Every job is done and the run waits for more.
    std::fs::write(dir.join("inbox/second.md"), "the second task\n").unwrap();
    wait("w-second");
    assert!(seen("w-second").contains("the second task"));
    let status = h1(&["status"]);
    assert!(
        !status.contains("w-.hidden") && !status.contains("w-notes"),
        "{status}"
    );

    // A killed daemon resumes the run and does no job twice.
    let kill_daemon = || {
        std::thread::sleep(Duration::from_millis(500));
        let state = std::fs::read_dir(dir.join("home/scopes")).unwrap();
        let state = state.flatten().next().unwrap().path();
        let info = std::fs::read_to_string(state.join("daemon.json")).unwrap();
        let info: serde_json::Value = serde_json::from_str(&info).unwrap();
        let killed = Command::new("kill")
            .args(["-9", &info["pid"].to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        std::thread::sleep(Duration::from_millis(500));
    };
    kill_daemon();
    std::fs::write(dir.join("inbox/third.md"), "the third task\n").unwrap();
    wait("w-third");
    wait("w-first");
    assert_eq!(seen("w-first").matches("the first task").count(), 1);

    // A done job removed while the daemon is dead, put back after a
    // restart that never saw the file, is still done: not run again.
    kill_daemon();
    std::fs::remove_file(dir.join("inbox/first.md")).unwrap();
    h1(&["status"]);
    kill_daemon();
    std::fs::write(dir.join("inbox/first.md"), "the first task\n").unwrap();
    wait("w-first");
    assert_eq!(seen("w-first").matches("the first task").count(), 1);
    h1(&["down"]);
}

#[test]
fn a_missing_folder_that_appears_and_a_non_utf8_file_are_reported_not_fatal() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("jobs-folder-late");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bp = r#"house "h" { run = ["sh", "-c", "printf '%s\n' \"$1\" >> \"seen-$H1_UNIT\"; h1 done; sleep 60", "x"] }
        production "w" { houses = ["h"] brief = "common words for ${unit}" jobs = "inbox" }"#;
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let h1 = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env("H1_SCOPE", &dir)
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    // The folder does not exist yet: the run waits, it does not fail.
    h1(&["up", "t.bp"]);
    assert!(!h1(&["status"]).contains("w-good"));
    std::fs::create_dir_all(dir.join("inbox")).unwrap();
    std::fs::write(dir.join("inbox/bad.md"), [0xff, 0xfe, b'\n']).unwrap();
    std::fs::write(dir.join("inbox/good.md"), "the good task\n").unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while !h1(&["status"])
        .lines()
        .any(|l| l.starts_with("w-good") && l.contains(" done "))
    {
        assert!(
            Instant::now() < end,
            "never done: w-good\n{}",
            h1(&["status"])
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let mut history = String::new();
    while Instant::now() < end {
        history = h1(&["history"]);
        if history.contains("skipped") && history.contains("bad.md") {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let status = h1(&["status"]);
    let seen = std::fs::read_to_string(dir.join("seen-w-good")).unwrap();
    h1(&["down"]);
    assert!(seen.contains("the good task"), "{seen}");
    assert!(!status.lines().any(|l| l.starts_with("w-bad")), "{status}");
    assert!(
        history.contains("skipped") && history.contains("bad.md"),
        "non-UTF-8 job was silently ignored:\n{history}"
    );
}
