//! A production with `review` has a fresh session judge each finished unit.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// Start a plan in a scratch scope and wait for `until` in `h1 status`.
fn run(name: &str, bp: &str, until: &str) -> (PathBuf, String) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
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
    let up = h1(&["up", "t.bp"]);
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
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
