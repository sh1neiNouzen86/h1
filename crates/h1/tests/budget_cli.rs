//! `defaults { max_sessions }` and `--max-sessions`: a team that would go past the limit is refused
//! before anything opens, counting sessions that are already live.
#![cfg(unix)]

use std::fs;
use std::process::Command;

const TEAM: &str = r#"battleplan 1
defaults {
  model_policy = "system-one"
  sandbox = "local"
  max_sessions = 2
}
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "a" { kind = "h1" role = "commander" model = "system-one" open { command = ["cat"] detached = true } }
harness "b" { kind = "h1" role = "worker" parent = "a" model = "system-one" open { command = ["cat"] detached = true } }
team "default" { root = "a" members = ["b"] }
"#;

/// Stops the pre-existing session when dropped, so a failed assertion never leaks a host process.
struct StopOnDrop<'a>(&'a std::path::Path);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = h1(self.0, &["stop", "-n", "already"]);
    }
}

fn h1(dir: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_h1"))
        .args(args)
        .env("H1_DIR", dir)
        .env("H1_BIN", env!("CARGO_BIN_EXE_h1"))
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

#[test]
fn a_team_past_the_session_limit_is_refused_before_anything_opens() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let bp = work.path().join("team.bp");
    fs::write(&bp, TEAM).unwrap();
    let file = bp.to_str().unwrap();

    // two sessions fit a limit of two, on their own.
    let (ok, _, err) = h1(dir.path(), &["plan", file]);
    assert!(ok, "{err}");
    // the flag lowers the limit; the file's own limit is still honoured without it.
    let (ok, _, err) = h1(dir.path(), &["plan", file, "--max-sessions", "1"]);
    assert!(
        !ok && err.contains("session limit 1: 0 live + 2 to open is 2"),
        "{err}"
    );
    let (ok, _, err) = h1(
        dir.path(),
        &["up", file, "--dry-run", "--max-sessions", "1"],
    );
    assert!(!ok && err.contains("refusing to open anything"), "{err}");

    // one session already live: 1 + 2 > 2, so `up` refuses and opens nothing, writes no manifest.
    let (ok, out, err) = h1(
        dir.path(),
        &["open", "-n", "already", "--detached", "--", "cat"],
    );
    assert!(ok, "{out} {err}");
    let _cleanup = StopOnDrop(dir.path());
    let (ok, _, err) = h1(dir.path(), &["up", file]);
    assert!(
        !ok && err.contains("session limit 2: 1 live + 2 to open is 3"),
        "{err}"
    );
    let listed = h1(dir.path(), &["list"]).1;
    assert!(
        listed.contains("already") && !listed.contains(" a ") && !listed.contains("\nb "),
        "{listed}"
    );
    assert!(
        !dir.path().join("graphs").exists()
            || fs::read_dir(dir.path().join("graphs"))
                .unwrap()
                .next()
                .is_none()
    );
}
