//! Standing rules: every unit is told them, and a gate holds back `done`.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn a_unit_is_told_the_rule_and_is_not_done_until_its_gate_passes() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("rules-gate");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The unit keeps its brief, then says it is done until H1 agrees.
    let bp = r#"house "h" { run = ["sh", "-c", "printf '%s' \"$1\" > seen; while :; do h1 done; sleep 1; done", "x"] }
        production "w" { houses = ["h"] brief = "work" }"#;
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let h1 = |args: &[&str], unit: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_h1"));
        command
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env("H1_SCOPE", &dir)
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0");
        if unit {
            command.env("H1_UNIT", "w-1");
        }
        let out = command.output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let added = h1(
        &[
            "rule",
            "add",
            "serve nothing here",
            "--check",
            "test -f allowed",
        ],
        false,
    );
    assert!(added.contains("added [1]"), "{added}");
    assert!(h1(&["rule", "rm", "1"], true).contains("a unit cannot"));

    let wait = |what: &[&str], want: &str| {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let out = h1(what, false);
            if out.contains(want) {
                return out;
            }
            assert!(Instant::now() < end, "no {want:?} in\n{out}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    h1(&["up", "t.bp"], false);
    let events = wait(&["events"], "not_done");
    assert!(events.contains("standing rule [1]"), "{events}");
    let brief = std::fs::read_to_string(dir.join("seen")).unwrap();
    assert!(brief.contains("serve nothing here"), "{brief}");
    assert!(!h1(&["status"], false).contains("objective met"));

    std::fs::write(dir.join("allowed"), "").unwrap();
    wait(&["status"], "objective met");
    h1(&["down"], false);
}
