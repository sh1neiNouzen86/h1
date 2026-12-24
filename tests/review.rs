//! A production with `review` has a fresh session judge each finished unit.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// Start a plan in a scratch scope and wait for `until` in `h1 status`.
fn run(name: &str, bp: &str, until: &str) -> (PathBuf, String) {
    run_files(name, bp, until, &[])
}

fn run_files(name: &str, bp: &str, until: &str, files: &[(&str, &str)]) -> (PathBuf, String) {
    run_mid(name, bp, until, files, None)
}

/// Like `run`, but kill the daemon once `mid` exists in the scope; the
/// next status call starts a new daemon, which resumes the plan.
fn run_restart(name: &str, bp: &str, mid: &str, until: &str) -> (PathBuf, String) {
    run_mid(name, bp, until, &[], Some(mid))
}

fn run_mid(
    name: &str,
    bp: &str,
    until: &str,
    files: &[(&str, &str)],
    mid: Option<&str>,
) -> (PathBuf, String) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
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
    let mut up = h1(&["up", "t.bp"]);
    let mut end = Instant::now() + Duration::from_secs(60);
    let mut mid = mid;
    let status = loop {
        if let Some(file) = mid
            && dir.join(file).exists()
        {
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
            up.clear();
            mid = None;
            end = Instant::now() + Duration::from_secs(60);
        }
        let status = h1(&["status"]);
        if status
            .lines()
            .any(|l| l.split_whitespace().take(2).collect::<Vec<_>>().join(" ") == until)
        {
            break status;
        }
        assert!(Instant::now() < end, "never {until}\n{up}\n{status}");
        std::thread::sleep(Duration::from_millis(200));
    };
    h1(&["down"]);
    (dir, status)
}

/// A reviewer that wants `out` to say "two".
const REVIEWER: &str = r#"house "r" { run = ["sh", "-c", "f=$(printf '%s' \"$1\" | grep -o '/[^ ]*[.]answer' | head -1); if grep -q two out; then echo Yes. > \"$f\"; else echo out should say two > \"$f\"; fi; h1 done; sleep 60", "x"] }"#;

#[test]
fn work_sent_back_is_redone_before_dependents_start() {
    let bp = format!(
        r#"{REVIEWER}
        house "w" {{ run = ["sh", "-c", "case \"$1\" in *'out should say two'*) echo two > out;; *) echo one > out;; esac; h1 done; sleep 60", "x"] }}
        house "n" {{ run = ["sh", "-c", "cat out > seen; h1 done; sleep 60", "x"] }}
        production "w" {{ houses = ["w"] brief = "write out for {{unit}}" review = {{ house = "r" }} }}
        production "next" {{ houses = ["n"] brief = "y" after = ["w"] }}"#
    );
    let (dir, status) = run("review-back", &bp, "next-1 done");
    let seen = std::fs::read_to_string(dir.join("seen")).unwrap();
    assert_eq!(seen.trim(), "two", "{status}");
    assert!(status.contains("w-1-review-2"), "{status}");
    assert!(!status.contains("w-1-review-3"), "{status}");
}

#[test]
fn work_that_stays_wrong_fails_and_blocks_dependents() {
    let bp = format!(
        r#"{REVIEWER}
        house "w" {{ run = ["sh", "-c", "echo one > out; h1 done; sleep 60", "x"] }}
        production "w" {{ houses = ["w"] brief = "x" review = {{ house = "r" }} }}
        production "next" {{ houses = ["w"] brief = "y" after = ["w"] }}"#
    );
    let (_, status) = run("review-never", &bp, "next-1 failed");
    let w = status.lines().find(|l| l.starts_with("w-1 ")).unwrap();
    assert!(w.contains("failed"), "{status}");
    assert!(
        w.contains("review still objects: out should say two"),
        "{status}"
    );
}

#[test]
fn review_applies_to_a_job_from_the_folder() {
    let bp = format!(
        r#"{REVIEWER}
        house "w" {{ run = ["sh", "-c", "case \"$1\" in *'out should say two'*) echo two > out;; *) echo one > out;; esac; h1 done; sleep 60", "x"] }}
        production "w" {{ houses = ["w"] brief = "write out" jobs = "inbox" review = {{ house = "r" }} }}"#
    );
    let (dir, status) = run_files(
        "review-jobs",
        &bp,
        "w-job1-review-2 done",
        &[("inbox/job1.md", "write out\n")],
    );
    let out = std::fs::read_to_string(dir.join("out")).unwrap();
    assert_eq!(out.trim(), "two", "{status}");
}

#[test]
fn sent_back_work_reruns_even_though_its_done_check_passes() {
    let bp = format!(
        r#"{REVIEWER}
        house "w" {{ run = ["sh", "-c", "echo run >> runs; case \"$1\" in *'out should say two'*) echo two > out;; *) echo one > out;; esac; h1 done; sleep 60", "x"] }}
        house "n" {{ run = ["sh", "-c", "cat out > seen; h1 done; sleep 60", "x"] }}
        production "w" {{ houses = ["w"] brief = "write out" done = "file:out" review = {{ house = "r" }} }}
        production "next" {{ houses = ["n"] brief = "y" after = ["w"] }}"#
    );
    let (dir, status) = run("review-done-check", &bp, "next-1 done");
    let seen = std::fs::read_to_string(dir.join("seen")).unwrap();
    assert_eq!(seen.trim(), "two", "{status}");
    let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 2, "{status}");
}

#[test]
fn a_review_running_when_the_daemon_dies_is_asked_again() {
    let bp = r#"
        house "r" { run = ["sh", "-c", "if [ -f reviewed ]; then f=$(printf '%s' \"$1\" | grep -o '/[^ ]*[.]answer' | head -1); echo Yes. > \"$f\"; h1 done; else touch reviewed; fi; sleep 60", "x"] }
        house "w" { run = ["sh", "-c", "echo run >> runs; echo two > out; h1 done; sleep 60", "x"] }
        house "n" { run = ["sh", "-c", "cat out > seen; h1 done; sleep 60", "x"] }
        production "w" { houses = ["w"] brief = "write out" review = { house = "r" } }
        production "next" { houses = ["n"] brief = "y" after = ["w"] }"#;
    let (dir, status) = run_restart("review-restart", bp, "reviewed", "next-1 done");
    let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 1, "{status}");
    let seen = std::fs::read_to_string(dir.join("seen")).unwrap();
    assert_eq!(seen.trim(), "two", "{status}");
}
