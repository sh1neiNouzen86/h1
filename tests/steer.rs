//! What was sent to a unit survives its respawn, and a new try starts clean.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

struct Scope {
    dir: PathBuf,
}

impl Scope {
    fn new(name: &str) -> Scope {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("steer-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        // Its own git root, or the scope is whatever repository holds the build.
        let init = Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(dir.join("repo"))
            .status();
        assert!(init.unwrap().success());
        // Each try writes the brief it was started with, then waits.
        std::fs::write(
            dir.join("repo/h1.bp"),
            r#"battleplan 1
house "shell" { run = ["sh", "-c", "printf '%s' \"$1\" > \"$(mktemp brief.XXXXXX)\"; sleep 60", "agent"] }
production "job" { houses = ["shell"] brief = "the job" done = "file:never" }
"#,
        )
        .unwrap();
        Scope { dir }
    }

    fn h1(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(self.dir.join("repo"))
            .env("H1_HOME", self.dir.join("home"))
            .env_remove("H1_SCOPE")
            .env_remove("H1_UNIT")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn briefs(&self) -> Vec<String> {
        std::fs::read_dir(self.dir.join("repo"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("brief."))
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .filter(|t| !t.is_empty())
            .collect()
    }

    fn wait_briefs(&self, n: usize) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.briefs().len() < n {
            assert!(Instant::now() < end, "{}", self.h1(&["status"]));
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.h1(&["down"]);
    }
}

#[test]
fn send_survives_respawn() {
    let s = Scope::new("send");
    s.h1(&["up", "h1.bp"]);
    s.wait_briefs(1);
    s.h1(&["send", "job-1", "use the blue one"]);
    s.h1(&["send", "job-1", "use the blue one"]);
    s.h1(&["send", "--no-enter", "job-1", "zzkeystroke"]);
    s.h1(&["kill", "job-1"]);
    s.wait_briefs(2);
    let briefs = s.briefs();
    let kept: usize = briefs
        .iter()
        .map(|b| b.matches("use the blue one").count())
        .sum();
    assert_eq!(kept, 1, "{briefs:?}");
    assert!(
        !briefs.iter().any(|b| b.contains("zzkeystroke")),
        "{briefs:?}"
    );
}

#[test]
fn respawn_clears_stale_note() {
    let s = Scope::new("note");
    s.h1(&["up", "h1.bp"]);
    s.wait_briefs(1);
    s.h1(&["kill", "job-1"]);
    s.wait_briefs(2);
    let status = s.h1(&["status"]);
    let unit = status.lines().find(|l| l.starts_with("job-1")).unwrap();
    assert!(unit.contains("running"), "{status}");
    assert!(!unit.contains("killed by hand"), "{status}");
}
