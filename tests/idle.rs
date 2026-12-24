//! A finished run stops by itself even while something keeps asking about it.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// Ask `h1 status` five times a second for up to `secs`; true once the
/// daemon is gone.
fn gone_while_watched(name: &str, unit: &str, secs: u64) -> (bool, String) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bp = format!(
        r#"house "h" {{ run = ["sh", "-c", "{unit}", "x"] }}
        production "w" {{ houses = ["h"] brief = "x" respawn = 0 }}"#
    );
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let h1 = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env("H1_SCOPE", &dir)
            .env("H1_IDLE", "3")
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    h1(&["up", "t.bp"]);
    let end = Instant::now() + Duration::from_secs(secs);
    let mut status = h1(&["status"]);
    while Instant::now() < end && !status.contains("nothing is running") {
        std::thread::sleep(Duration::from_millis(200));
        status = h1(&["status"]);
    }
    let gone = status.contains("nothing is running");
    if !gone {
        h1(&["down"]);
    }
    (gone, status)
}

#[test]
fn a_run_all_done_stops_though_watched() {
    let (gone, status) = gone_while_watched("idle-done", "h1 done; sleep 60", 30);
    assert!(gone, "{status}");
}

#[test]
fn a_run_with_a_failed_unit_stays_while_watched() {
    let (gone, status) = gone_while_watched("idle-failed", "sleep 1; exit 1", 12);
    assert!(!gone, "{status}");
    assert!(status.contains("failed"), "{status}");
}
