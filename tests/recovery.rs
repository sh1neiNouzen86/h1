//! A run outlives a shutdown, a damaged state record, a plan that will not
//! build and a killed daemon, and no unit that was done runs again.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Scope {
    home: PathBuf,
    dir: PathBuf,
}

impl Scope {
    fn h1(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&self.dir)
            .env("H1_HOME", &self.home)
            .env("H1_SCOPE", &self.dir)
            .env_remove("H1_SERVICE")
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env_remove("H1_IDLE")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (good, text) = self.h1(args);
        assert!(good, "h1 {args:?} failed: {text}");
        text
    }

    fn done(&self, unit: &str) -> bool {
        let text = self.ok(&["status"]);
        text.lines()
            .any(|l| l.starts_with(unit) && l.contains(" done "))
    }

    /// How often `unit` has been started.
    fn starts(&self, unit: &str) -> usize {
        let text = std::fs::read_to_string(self.dir.join("ran.log")).unwrap_or_default();
        text.lines().filter(|l| *l == unit).count()
    }

    fn state(&self) -> PathBuf {
        let mut scopes = std::fs::read_dir(self.home.join("scopes")).unwrap();
        scopes.next().unwrap().unwrap().path()
    }

    /// Signal the daemon and wait until it is gone.
    fn signal(&self, signal: &str) {
        let info = std::fs::read_to_string(self.state().join("daemon.json")).unwrap();
        let info: serde_json::Value = serde_json::from_str(&info).unwrap();
        let pid = info["pid"].as_u64().unwrap().to_string();
        let kill = |signal: &str| Command::new("kill").args([signal, &pid]).output();
        assert!(kill(signal).unwrap().status.success());
        wait("the daemon is gone", || {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
            let zombie = stat.is_ok_and(|s| s.contains(") Z "));
            zombie || !kill("-0").unwrap().status.success()
        });
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(25);
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn damage(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    bytes[..64].fill(b'x');
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn done_units_survive_shutdown_damage_a_broken_plan_and_down() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recovery");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("scope")).unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    let scope = Scope {
        home: base.join("home"),
        dir: base.join("scope"),
    };
    // u-1 finishes at once; u-2 waits for the file `go`.
    std::fs::write(
        scope.dir.join("t.bp"),
        "house \"h\" { run = [\"sh\", \"agent.sh\"] slots = 2 }\nproduction \"u\" { houses = [\"h\"] units = 2 brief = \"job\" stall = \"10m\" }\n",
    )
    .unwrap();
    std::fs::write(
        scope.dir.join("agent.sh"),
        "echo $H1_UNIT >> ran.log\nif [ $H1_UNIT = u-2 ]; then while [ ! -e go ]; do sleep 0.1; done; fi\nh1 done\nsleep 60\n",
    )
    .unwrap();
    scope.ok(&["up", "t.bp"]);
    wait("u-1 done and u-2 started", || {
        scope.starts("u-2") == 1 && scope.done("u-1")
    });
    // The record is written on the daemon's next tick.
    std::thread::sleep(Duration::from_millis(600));

    // A shutdown signals the daemon; the newest record file is then damaged.
    scope.signal("-TERM");
    let events = scope.state().join("events");
    let log = events.join(format!("{:020}.h1e", 1));
    damage(&log);
    let (good, report) = scope.h1(&["doctor"]);
    assert!(!good && report.contains("state record damaged"), "{report}");
    assert!(report.contains("has not ended (done: u-1)"), "{report}");
    assert!(!scope.state().join("daemon.json").exists(), "{report}");

    // The plan is gone too: the run cannot resume, and keeps what was done.
    std::fs::rename(scope.dir.join("t.bp"), scope.dir.join("away")).unwrap();
    let said = scope.ok(&["status"]);
    assert!(said.contains("could not resume"), "{said}");
    assert!(events.join(format!("{:020}.h1e.damaged", 1)).exists());
    std::fs::rename(scope.dir.join("away"), scope.dir.join("t.bp")).unwrap();
    let said = scope.ok(&["up", "t.bp"]);
    assert!(said.contains("not run again: u-1"), "{said}");
    wait("u-2 started again", || scope.starts("u-2") == 2);
    std::thread::sleep(Duration::from_millis(600));

    // A killed daemon, then `down`: nothing resumes, the next `up` still skips.
    scope.signal("-KILL");
    let said = scope.ok(&["down"]);
    assert!(said.contains("will not resume by itself"), "{said}");
    let (_, said) = scope.h1(&["status"]);
    assert!(said.contains("nothing is running"), "{said}");
    std::fs::write(scope.dir.join("go"), "").unwrap();
    scope.ok(&["up", "t.bp"]);
    wait("u-2 done", || scope.done("u-2"));
    scope.ok(&["down"]);
    assert_eq!(scope.starts("u-1"), 1, "a done unit ran again");
    assert_eq!(scope.starts("u-2"), 3);
}
