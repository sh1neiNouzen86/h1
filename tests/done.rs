//! A unit that says it is done too early is told why it is not.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn a_failed_done_check_is_typed_to_the_unit_that_claimed() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("done-said");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Claims at once, reads what it is told, then does the work and claims again.
    let bp = r#"house "h" { run = ["sh", "-c", "h1 done; read -r line; printf '%s' \"$line\" > told; touch made; h1 done; sleep 60", "x"] }
        production "w" { houses = ["h"] brief = "x" done = "cmd:sleep 1; test -f made || { echo no file made yet; false; }" }"#;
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
    h1(&["up", "t.bp"]);
    let end = Instant::now() + Duration::from_secs(30);
    // The state column: the note says `waiting: done check` while still running.
    while !h1(&["status"])
        .lines()
        .any(|l| l.starts_with("w-1") && l.split_whitespace().nth(1) == Some("done"))
    {
        assert!(Instant::now() < end, "never done\n{}", h1(&["status"]));
        std::thread::sleep(Duration::from_millis(200));
    }
    let told = std::fs::read_to_string(dir.join("told")).unwrap();
    assert!(told.starts_with("h1: not done yet: "), "{told}");
    assert!(told.contains("failed: no file made yet"), "{told}");
    h1(&["down"]);
}
