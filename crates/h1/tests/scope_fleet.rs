//! Scope + daemon integration: one H1 instance per scope, same-scope reuse,
//! fault isolation between sessions, and duplicate-name refusal.
//!
//! Spawns throwaway `h1 daemon` instances on private H1_DIR/H1_SCOPE values;
//! never touches the host daemon.

use std::{
    process::Command,
    time::{Duration, Instant},
};

use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_h1")
}

fn h1(base: &TempDir, scope: &str, args: &[&str]) -> std::process::Output {
    Command::new(bin())
        .args(args)
        .env("H1_DIR", base.path())
        .env("H1_SCOPE", scope)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("spawn h1")
}

/// Raw daemon request over the scope's daemon.sock, found by walking the base dir.
fn daemon_request(base: &TempDir, payload: &str) -> serde_json::Value {
    use std::os::unix::net::UnixStream;
    let sock = walk_for(base.path())
        .into_iter()
        .find(|p| p.ends_with("daemon.sock"));
    let sock = sock.expect("no daemon.sock under base dir");
    let mut conn = UnixStream::connect(&sock).expect("connect daemon.sock");
    conn.set_read_timeout(Some(Duration::from_secs(10))).ok();
    use std::io::{BufRead, BufReader, Write};
    conn.write_all(payload.as_bytes()).ok();
    conn.write_all(b"\n").ok();
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line).ok();
    serde_json::from_str(&line).unwrap_or(serde_json::Value::Null)
}

fn walk_for(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk_for(&path));
            } else if path.file_name().is_some_and(|n| n == "daemon.sock") {
                out.push(path);
            }
        }
    }
    out
}

fn pid_of(stdout: &[u8]) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(&String::from_utf8_lossy(stdout))
        .ok()
        .and_then(|v| v.get("pid").cloned())
        .unwrap_or(serde_json::Value::Null)
}

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn session_names(base: &TempDir, scope: &str) -> Vec<String> {
    let out = h1(base, scope, &["list", "--json"]);
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.get("name").and_then(|n| n.as_str().map(String::from)))
        .collect()
}

#[test]
fn one_daemon_per_scope_sessions_isolated() {
    let dir_a = TempDir::new().unwrap();

    // First call in scope A starts one daemon; reuse for the rest (count via status).
    let out = h1(
        &dir_a,
        "fleet-a",
        &["daemon", "start", "--json", "--timeout", "10"],
    );
    assert!(
        out.status.success(),
        "daemon start failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first_pid = pid_of(&out.stdout);
    // A second `daemon start` in the same scope must reuse, not duplicate.
    let again = h1(
        &dir_a,
        "fleet-a",
        &["daemon", "start", "--json", "--timeout", "2"],
    );
    assert!(again.status.success(), "daemon start failed twice");
    let again_pid = pid_of(&again.stdout);
    assert_eq!(
        first_pid, again_pid,
        "second daemon start did not reuse the same instance"
    );

    // Eight concurrent disposable agents in one scope.
    for i in 0..8 {
        let out = h1(
            &dir_a,
            "fleet-a",
            &[
                "open",
                "-n",
                &format!("fleet-{i}"),
                "--detached",
                "--",
                "sleep",
                "300",
            ],
        );
        assert!(
            out.status.success(),
            "open fleet-{i} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    wait_until(Duration::from_secs(20), || {
        session_names(&dir_a, "fleet-a").len() >= 8
    });
    let names = session_names(&dir_a, "fleet-a");
    assert!(names.len() >= 8, "expected 8 sessions, got {names:?}");

    // One agent hangs/fails: stop it; the other seven must be untouched.
    let out = h1(&dir_a, "fleet-a", &["stop", "-n", "fleet-3"]);
    assert!(out.status.success(), "stop fleet-3 failed");
    assert!(
        wait_until(Duration::from_secs(10), || !session_names(
            &dir_a, "fleet-a"
        )
        .iter()
        .any(|n| n == "fleet-3")),
        "fleet-3 did not die"
    );
    let names = session_names(&dir_a, "fleet-a");
    for i in [0, 1, 2, 4, 5, 6, 7] {
        assert!(
            names.contains(&format!("fleet-{i}")),
            "session fleet-{i} was disturbed: {names:?}"
        );
    }

    // One agent floods output; the others must stay responsive and the flooded
    // session's event queue must show wrapper activity.
    let flood = h1(
        &dir_a,
        "fleet-a",
        &[
            "open",
            "-n",
            "flood",
            "--detached",
            "--",
            "sh",
            "-c",
            "while true; do echo flood-line; done",
        ],
    );
    assert!(flood.status.success(), "flood open failed");
    std::thread::sleep(Duration::from_secs(2));
    for i in [0, 1, 2, 4] {
        let st = h1(&dir_a, "fleet-a", &["status", "-n", &format!("fleet-{i}")]);
        assert!(
            st.status.success(),
            "status fleet-{i} unresponsive after flood"
        );
    }
    let events = daemon_request(&dir_a, "{\"op\":\"session_events\",\"name\":\"flood\"}");
    let count = events["events"].as_array().map(|a| a.len()).unwrap_or(0);
    assert!(count > 0, "flood session has no lifecycle events: {events}");

    // Duplicate name refused in the same scope.
    let dup = h1(
        &dir_a,
        "fleet-a",
        &["open", "-n", "fleet-0", "--detached", "--", "sleep", "5"],
    );
    assert!(!dup.status.success(), "duplicate name was accepted");

    // Scope B: same base dir, different scope -> own daemon, own empty view.
    let out = h1(
        &dir_a,
        "fleet-b",
        &["daemon", "start", "--json", "--timeout", "10"],
    );
    assert!(out.status.success(), "daemon B start failed");
    assert_ne!(
        pid_of(&out.stdout),
        pid_of(&h1(&dir_a, "fleet-a", &["daemon", "status", "--json"]).stdout)
    );
    let names_b = session_names(&dir_a, "fleet-b");
    assert!(
        names_b.is_empty(),
        "scope B saw scope A sessions: {names_b:?}"
    );

    // Cleanup: stop both daemons (takes their sessions with them).
    let _ = h1(&dir_a, "fleet-a", &["daemon", "stop"]);
    let _ = h1(&dir_a, "fleet-b", &["daemon", "stop"]);
}
