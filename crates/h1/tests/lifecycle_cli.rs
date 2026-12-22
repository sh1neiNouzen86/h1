//! `h1 reap` and `h1 guard` against real detached sessions, each in its own private H1_DIR.
#![cfg(unix)]

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Lab {
    dir: tempfile::TempDir,
    names: Vec<&'static str>,
}

impl Lab {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("h1 dir"),
            names: Vec::new(),
        }
    }

    /// Runs h1 and returns (success, stdout, stderr).
    /// Per-scope session dir for the pinned scope, mirroring `scope::scope_dir`.
    fn scoped_dir(&self) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        "lifecycle-test".hash(&mut hasher);
        self.dir
            .path()
            .join("scopes")
            .join(format!("{:016x}", hasher.finish()))
    }

    fn h1(&self, args: &[&str]) -> (bool, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .env("H1_DIR", self.dir.path())
            .env("H1_SCOPE", "lifecycle-test")
            .env_remove("H1_PARENT_SCOPE")
            .env_remove("H1_SOCKET")
            .env_remove("H1_NAME")
            .output()
            .expect("run h1");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// Opens a detached session that prints `first_line` and then echoes input like a program waiting for work.
    fn open(&mut self, name: &'static str, first_line: &str) {
        let script = format!("echo '{first_line}'; exec cat");
        let (ok, out, err) =
            self.h1(&["open", "-n", name, "--detached", "--", "sh", "-c", &script]);
        assert!(ok, "open {name}: {out} {err}");
        self.names.push(name);
    }

    fn listed(&self) -> String {
        self.h1(&["list"]).1
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = self.h1(&["stop", "-n", name]);
        }
    }
}

/// Repeats `check` every 100 ms until it returns Some, for at most 15 s.
fn wait_for<T>(mut check: impl FnMut() -> Option<T>, what: &str) -> T {
    let begun = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(
            begun.elapsed() < Duration::from_secs(15),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn write_manifest(dir: &Path, run: &str, node: &str) {
    let manifest = serde_json::json!({
        "version": 1, "run": run, "team": "t", "source": "/x.bp", "root": node, "created_ms": 1,
        "nodes": [{
            "name": node, "harness": "w", "role": "worker", "parent": null,
            "requested_model": "system-one", "model": "m/x", "model_label": "x",
            "pick": { "via": "pinned", "reason": "test" }
        }],
        "edges": []
    });
    fs::create_dir_all(dir.join("graphs")).unwrap();
    fs::write(
        dir.join("graphs").join(format!("{run}.json")),
        manifest.to_string(),
    )
    .unwrap();
}

#[test]
fn reap_stops_only_the_finished_idle_session_and_needs_a_scope() {
    let mut lab = Lab::new();
    lab.open("done", "LAB-DONE");
    lab.open("busy", "working on it");

    let (ok, _, err) = lab.h1(&["reap"]);
    assert!(
        !ok && err.contains("say which sessions"),
        "no scope must be refused: {err}"
    );

    // the dry run reports the same decision the real run will make, and stops nothing.
    wait_for(
        || {
            lab.h1(&[
                "reap",
                "-n",
                "done",
                "-n",
                "busy",
                "--ttl",
                "1s",
                "--dry-run",
            ])
            .1
            .contains("would stop done")
            .then_some(())
        },
        "the finished session to be idle for the ttl",
    );
    assert!(lab.listed().contains("done"), "a dry run must stop nothing");

    let (ok, out, err) = lab.h1(&["reap", "-n", "done", "-n", "busy", "--ttl", "1s"]);
    assert!(ok, "{out} {err}");
    assert!(
        out.contains("finished done") && !out.contains("busy"),
        "{out}"
    );
    let listed = lab.listed();
    assert!(
        !listed.contains("done") && listed.contains("busy"),
        "only the finished one is stopped: {listed}"
    );
    let log = fs::read_to_string(lab.scoped_dir().join("reap.log")).expect("reap.log");
    assert!(log.contains("finished done"), "{log}");
}

#[test]
fn guard_renews_a_failed_session_and_records_it_in_the_run() {
    let mut lab = Lab::new();
    write_manifest(lab.dir.path(), "r1", "bad");
    lab.open("bad", "Error: API 529 overloaded");
    lab.open("other", "Error: API 529 overloaded");

    let (ok, _, err) = lab.h1(&["guard", "--run", "nosuch", "--once"]);
    assert!(!ok && err.contains("no run named"), "{err}");

    let (ok, out, err) = lab.h1(&["guard", "--run", "r1", "--dry-run"]);
    assert!(
        ok && out.contains("would renew bad") && !out.contains("other"),
        "{out} {err}"
    );
    assert!(
        !lab.scoped_dir().join("guard.log").exists(),
        "a dry run writes no log"
    );

    let (ok, out, err) = lab.h1(&["guard", "--run", "r1", "--once"]);
    assert!(ok, "{out} {err}");
    assert!(
        out.contains("renewed bad: ApiError, renew attempt 1"),
        "{out}"
    );
    assert!(
        !out.contains("other"),
        "guard must stay inside the run: {out}"
    );
    let log = fs::read_to_string(lab.scoped_dir().join("guard.log")).expect("guard.log");
    assert!(log.contains("renewed bad"), "{log}");
    let events =
        fs::read_to_string(lab.dir.path().join("graphs/r1.events.jsonl")).expect("run events");
    assert!(
        events.contains("\"node\":\"bad\"") && events.contains("\"kind\":\"renewed\""),
        "{events}"
    );
}
