//! Milestone 2 gate:
//! 1. Push Event Bus & typed `signal send --corr --wait-reply` round-trip latency benchmark (p95 < 50ms).
//! 2. Daemon-native auto-healing `guard` (soft 60% CTX / 0 edits -> write-first nudge -> hard 75% CTX -> failover).

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_h1")
}

/// Locate `<name>.sock` under `<dir>/scopes/*/` (one H1 instance per scope).
fn find_socket(dir: &Path, name: &str) -> std::path::PathBuf {
    let scopes = dir.join("scopes");
    if let Ok(entries) = std::fs::read_dir(&scopes) {
        for entry in entries.flatten() {
            let candidate = entry.path().join(format!("{name}.sock"));
            if candidate.exists() {
                return candidate;
            }
        }
    }
    dir.join(format!("{name}.sock"))
}

fn h1(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(binary())
        .env("H1_DIR", dir)
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME")
        .env_remove("H1_NO_DAEMON")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run h1")
}

#[cfg(unix)]
#[test]
fn m2_signal_roundtrip_p95_under_50ms_and_push_event_stream() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    assert!(h1(root, &["daemon", "start"]).status.success());
    assert!(
        h1(root, &["open", "--detached", "-n", "caller", "--", "cat"])
            .status
            .success()
    );
    assert!(
        h1(
            root,
            &["open", "--detached", "-n", "responder", "--", "cat"]
        )
        .status
        .success()
    );

    // Start a persistent push `signal listen` responder on `responder` that replies immediately
    // over the Unix socket whenever a request signal arrives (no polling!).
    let mut responder_listener = Command::new(binary())
        .env("H1_DIR", root)
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME")
        .args(["signal", "listen", "-n", "responder", "--signal", "ping"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = responder_listener.stdout.take().unwrap();
    let root_bg = root.to_path_buf();
    let responder_thread = thread::spawn(move || {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        // Session sockets live under <H1_DIR>/scopes/<hash(scope)>; find the
        // caller socket wherever the scoped session directory put it.
        let caller_sock = find_socket(&root_bg, "caller");
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if val.get("frame").and_then(Value::as_str) != Some("signal") {
                continue;
            }
            let corr = val
                .get("corr")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let reply_payload = serde_json::json!({
                "op": "signal_emit",
                "signal": {
                    "name": "pong",
                    "type": "json",
                    "from": "responder",
                    "corr": corr,
                    "data": { "ok": true }
                }
            });
            if let Ok(mut stream) = UnixStream::connect(&caller_sock) {
                let mut bytes = serde_json::to_vec(&reply_payload).unwrap();
                bytes.push(b'\n');
                let _ = stream.write_all(&bytes);
                let _ = stream.flush();
                let mut resp = String::new();
                let _ = BufReader::new(stream).read_line(&mut resp);
            }
        }
    });

    // Wait briefly for listener registration.
    thread::sleep(Duration::from_millis(120));

    // Measure 25 consecutive request/reply round-trips via `h1 signal send --wait-reply`.
    let mut latencies_ms = Vec::with_capacity(25);
    for i in 0..25 {
        let corr = format!("req-{i:02}");
        let t0 = Instant::now();
        let out = h1(
            root,
            &[
                "signal",
                "send",
                "-n",
                "caller",
                "--to",
                "responder",
                "ping",
                "--corr",
                &corr,
                "--text",
                "hello",
                "--wait-reply",
                "2000",
            ],
        );
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(
            out.status.success(),
            "iter {i} signal send --wait-reply failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reply["frame"], "signal");
        assert_eq!(reply["name"], "pong");
        assert_eq!(reply["corr"], corr);
        latencies_ms.push(elapsed_ms);
    }

    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p50 = latencies_ms[latencies_ms.len() / 2];
    let p95 = latencies_ms[((latencies_ms.len() as f64) * 0.95).ceil() as usize - 1];
    let max = *latencies_ms.last().unwrap();
    eprintln!(
        "M2 signal send --wait-reply CLI round-trip (N=25): p50={p50:.2}ms p95={p95:.2}ms max={max:.2}ms"
    );
    assert!(
        p95 < 50.0,
        "M2 gate failed: p95 {p95:.2}ms >= 50ms (samples: {latencies_ms:?})"
    );

    let _ = responder_listener.kill();
    let _ = responder_listener.wait();
    let _ = responder_thread.join();
    assert!(h1(root, &["daemon", "stop", "--force"]).status.success());
}

#[cfg(unix)]
#[test]
fn m2_daemon_native_guard_soft_nudge_then_hard_failover() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).unwrap();

    assert!(h1(root, &["daemon", "start"]).status.success());

    // Start daemon-wide push event stream (`h1 event --stream`) BEFORE spawning worker.
    let mut ev_stream = Command::new(binary())
        .env("H1_DIR", root)
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME")
        .args(["event", "--stream", "--no-replay", "--timeout-ms", "8000"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let ev_stdout = ev_stream.stdout.take().unwrap();
    let (ev_tx, ev_rx) = mpsc::channel::<Value>();
    thread::spawn(move || {
        for line in BufReader::new(ev_stdout).lines().map_while(Result::ok) {
            if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                let _ = ev_tx.send(val);
            }
        }
    });
    thread::sleep(Duration::from_millis(120));

    // Spawn a simulated agent that echoes received stdin lines and prints CTX footer updates.
    let sim_log = root.join("sim_received.log");
    let py = root.join("sim_agent.py");
    let py_code = [
        "import sys",
        "print('READY ctx: 25%', flush=True)",
        &format!(
            "log = open({:?}, 'a', buffering=1)",
            sim_log.display().to_string()
        ),
        "for line in sys.stdin:",
        "    line = line.strip()",
        "    log.write(line + '\\n')",
        "    if line == 'STEP_SOFT':",
        "        print('thinking... ctx: 64%', flush=True)",
        "    elif line == 'STEP_HARD':",
        "        print('still spinning... ctx: 78%', flush=True)",
    ]
    .join("\n");
    fs::write(&py, py_code).unwrap();

    assert!(
        h1(
            root,
            &[
                "open",
                "--detached",
                "-n",
                "worker",
                "--cwd",
                workdir.to_str().unwrap(),
                "--model",
                "primary-model",
                "--",
                "python3",
                py.to_str().unwrap(),
            ]
        )
        .status
        .success()
    );
    assert!(
        h1(
            root,
            &["wait", "-n", "worker", "--for", "READY", "-t", "5", "-q"]
        )
        .status
        .success()
    );

    // Attach daemon-native auto-healing guard: soft 60% CTX -> write-first nudge, hard 75% -> failover!
    let guard_out = h1(
        root,
        &[
            "guard",
            "-n",
            "worker",
            "--soft-ctx-pct",
            "60",
            "--max-ctx-pct",
            "75",
            "--fallback-model",
            "fallback-fast-model",
            "--on-breach",
            "failover",
        ],
    );
    assert!(
        guard_out.status.success(),
        "guard attach failed: {}",
        String::from_utf8_lossy(&guard_out.stderr)
    );

    // Trigger soft threshold (64% CTX, 0 file edits in workdir).
    assert!(
        h1(root, &["send", "-n", "worker", "-e", "STEP_SOFT"])
            .status
            .success()
    );

    let mut saw_soft_nudge = false;
    let mut saw_hard_failover = false;
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && !saw_soft_nudge {
        if let Ok(ev) = ev_rx.recv_timeout(Duration::from_millis(100))
            && ev["frame"] == "event"
            && ev["app"] == "worker"
            && ev["kind"] == "guard_nudge"
        {
            saw_soft_nudge = true;
        }
    }
    assert!(
        saw_soft_nudge,
        "expected daemon guard_nudge event at 64% CTX"
    );

    // Trigger hard threshold (78% CTX -> automatic failover to fallback-fast-model).
    assert!(
        h1(root, &["send", "-n", "worker", "-e", "STEP_HARD"])
            .status
            .success()
    );
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline && !saw_hard_failover {
        if let Ok(ev) = ev_rx.recv_timeout(Duration::from_millis(100))
            && ev["frame"] == "event"
            && ev["app"] == "worker"
            && ev["kind"] == "guard_failover"
        {
            assert_eq!(ev["detail"]["next_model"], "fallback-fast-model");
            saw_hard_failover = true;
        }
    }
    assert!(
        saw_hard_failover,
        "expected daemon guard_failover event at 78% CTX"
    );

    // Confirm both the write-first nudge AND `/model fallback-fast-model` were delivered to the PTY.
    thread::sleep(Duration::from_millis(100));
    let received = fs::read_to_string(&sim_log).unwrap_or_default();
    assert!(
        received.contains("[h1 guard]"),
        "expected write-first nudge in PTY log, got:\n{received}"
    );
    assert!(
        received.contains("/model fallback-fast-model"),
        "expected failover command in PTY log, got:\n{received}"
    );

    let _ = ev_stream.kill();
    let _ = ev_stream.wait();
    assert!(h1(root, &["daemon", "stop", "--force"]).status.success());
}
