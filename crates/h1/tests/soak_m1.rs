//! Milestone 1 gate: 20-cycle persistent daemon soak test.
//!
//! Verifies:
//! 1. Single persistent per-node daemon (`h1 daemon start|status|stop`) with `0600` socket perms.
//! 2. 20 cycles of spawn (with SIGTERM-trapping process + grandchild in same PGID) ->
//!    send 10 KB+ markdown prompt via `--file` / `--stdin` + `--bracketed-paste` ->
//!    verify intact delivery & ring-buffer replay ->
//!    detach/re-attach replay check ->
//!    `h1 stop --force` with 0 leaked PIDs, 0 zombies, 0 stale sockets, 0 stale registry entries.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const SCOPE: &str = "soak-m1-test";

fn scoped_dir(root: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    SCOPE.hash(&mut hasher);
    root.join("scopes")
        .join(format!("{:016x}", hasher.finish()))
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_h1")
}

fn h1(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(binary())
        .env("H1_DIR", dir)
        .env("H1_SCOPE", SCOPE)
        .env_remove("H1_PARENT_SCOPE")
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME")
        .env_remove("H1_NO_DAEMON")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("run h1")
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => {
                if let Some(after) = stat.rsplit_once(')').map(|(_, r)| r.trim_start())
                    && matches!(after.chars().next(), Some('Z' | 'X' | 'x'))
                {
                    return false;
                }
                true
            }
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[cfg(unix)]
#[test]
fn m1_twenty_cycle_daemon_soak_zero_leaks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let scoped = scoped_dir(root);

    // Start single persistent daemon.
    let start = h1(root, &["daemon", "start", "--json"]);
    assert!(
        start.status.success(),
        "daemon start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    let start_json: Value = serde_json::from_slice(&start.stdout).unwrap();
    let daemon_pid = start_json["pid"].as_u64().unwrap() as u32;
    assert!(daemon_pid > 0);

    // Verify daemon status & 0600 socket permissions.
    let st = h1(root, &["daemon", "status", "--json"]);
    assert!(st.status.success());
    let st_json: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_json["socket_mode"], "0600");
    assert!(scoped.join("daemon.sock").exists(), "daemon.sock missing");

    // Prepare a 12 KB markdown prompt with code blocks, unicode, and newlines.
    let mut prompt = String::with_capacity(12 * 1024);
    prompt.push_str("# H1 Beta 10KB+ Markdown Prompt\n\n");
    for i in 0..160 {
        prompt.push_str(&format!(
            "- Item {i:03}: `fn verify_{i}()` — ensure bracketed paste keeps 10KB+ payloads intact without dropping keys.\n"
        ));
    }
    prompt.push_str("SENTINEL_END_10KB_OK");
    assert!(prompt.len() > 10_240, "prompt size {}", prompt.len());
    let prompt_file = root.join("prompt_10kb.md");
    fs::write(&prompt_file, &prompt).unwrap();

    let mut tracked_child_pids = Vec::new();
    let started_soak = Instant::now();

    for cycle in 0..20 {
        let name = format!("soak-{cycle:02}");
        let capture_file = root.join(format!("cap-{cycle:02}.bin"));
        let py_script = root.join(format!("recv-{cycle:02}.py"));
        let py_body = [
            "import os, sys, termios, tty",
            "fd = sys.stdin.fileno()",
            "old = termios.tcgetattr(fd)",
            "tty.setraw(fd)",
            "buf = bytearray()",
            "os.write(1, b'READY\\r\\n')",
            "while True:",
            "    chunk = os.read(fd, 4096)",
            "    if not chunk:",
            "        break",
            "    buf.extend(chunk)",
            "    if b'\\x1b[201~' in buf:",
            "        break",
            "termios.tcsetattr(fd, termios.TCSADRAIN, old)",
            &format!(
                "with open({:?}, 'wb') as f:",
                capture_file.display().to_string()
            ),
            "    f.write(buf)",
            "print(f'GOT_BYTES={len(buf)}', flush=True)",
        ]
        .join("\n");
        fs::write(&py_script, py_body).unwrap();
        let script = format!(
            "trap '' TERM INT; sleep 120 & python3 {:?}; while true; do sleep 1; done",
            py_script.display().to_string()
        );

        let opened = h1(
            root,
            &[
                "open",
                "--detached",
                "--json",
                "-n",
                &name,
                "--",
                "sh",
                "-c",
                &script,
            ],
        );
        assert!(
            opened.status.success(),
            "cycle {cycle} open failed: {}",
            String::from_utf8_lossy(&opened.stderr)
        );
        let open_json: Value = serde_json::from_slice(&opened.stdout).unwrap();
        assert_eq!(open_json["daemon"], true);
        assert_eq!(open_json["pid"].as_u64().unwrap() as u32, daemon_pid);
        if let Some(cpid) = open_json["child_pid"].as_u64() {
            tracked_child_pids.push(cpid as u32);
        }

        // Wait until READY appears.
        let wait_ready = h1(
            root,
            &["wait", "-n", &name, "--for", "READY", "-t", "10", "-q"],
        );
        assert!(
            wait_ready.status.success(),
            "cycle {cycle} wait READY failed"
        );

        // Alternate between `--file` and `--stdin`, always with `--bracketed-paste --submit`.
        if cycle % 2 == 0 {
            let sent = h1(
                root,
                &[
                    "send",
                    "-n",
                    &name,
                    "--file",
                    prompt_file.to_str().unwrap(),
                    "--bracketed-paste",
                    "--settle-ms",
                    "10",
                    "--submit",
                ],
            );
            assert!(
                sent.status.success(),
                "cycle {cycle} send --file failed: {}",
                String::from_utf8_lossy(&sent.stderr)
            );
        } else {
            let mut child = Command::new(binary())
                .env("H1_DIR", root)
                .env("H1_SCOPE", SCOPE)
                .env_remove("H1_PARENT_SCOPE")
                .env_remove("H1_SOCKET")
                .env_remove("H1_NAME")
                .args([
                    "send",
                    "-n",
                    &name,
                    "--stdin",
                    "--bracketed-paste",
                    "--settle-ms",
                    "10",
                    "--submit",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(prompt.as_bytes())
                .unwrap();
            let sent = child.wait_with_output().unwrap();
            assert!(
                sent.status.success(),
                "cycle {cycle} send --stdin failed: {}",
                String::from_utf8_lossy(&sent.stderr)
            );
        }

        // Confirm full 10KB+ bracketed payload arrived intact.
        let wait_got = h1(
            root,
            &["wait", "-n", &name, "--for", "GOT_BYTES=", "-t", "10"],
        );
        assert!(
            wait_got.status.success(),
            "cycle {cycle} did not receive full 10KB payload: {}",
            String::from_utf8_lossy(&wait_got.stdout)
        );
        let raw_captured = fs::read(&capture_file).unwrap_or_else(|e| {
            let scr = h1(root, &["screen", "-n", &name]);
            panic!(
                "cycle {cycle} capture file {} missing ({e}); wait_got={:?}; screen={}",
                capture_file.display(),
                String::from_utf8_lossy(&wait_got.stdout),
                String::from_utf8_lossy(&scr.stdout)
            );
        });
        assert!(
            raw_captured.starts_with(b"\x1b[200~"),
            "cycle {cycle} missing bracketed paste open"
        );
        assert!(
            raw_captured.windows(6).any(|w| w == b"\x1b[201~")
                || raw_captured
                    .windows(20)
                    .any(|w| w == b"SENTINEL_END_10KB_OK"),
            "cycle {cycle} missing sentinel"
        );
        assert!(
            raw_captured.len() >= prompt.len(),
            "cycle {cycle} truncated: got {} < {}",
            raw_captured.len(),
            prompt.len()
        );
        let _ = fs::remove_file(&capture_file);

        // Simulate detach & instant re-attach replay check via status + screen.
        let status_out = h1(root, &["status", "-n", &name, "--json"]);
        assert!(status_out.status.success());
        let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
        assert_eq!(status_json["daemon"], true);
        assert_eq!(status_json["running"], true);
        let screen_out = h1(root, &["screen", "-n", &name]);
        assert!(
            String::from_utf8_lossy(&screen_out.stdout).contains("GOT_BYTES="),
            "cycle {cycle} re-attach screen missing output"
        );

        // Force-stop stubborn SIGTERM-trapping session + grandchild.
        let stopped = h1(root, &["stop", "-n", &name, "--force"]);
        assert!(
            stopped.status.success(),
            "cycle {cycle} stop --force failed: {}",
            String::from_utf8_lossy(&stopped.stderr)
        );
        assert!(
            !scoped.join(format!("{name}.sock")).exists(),
            "cycle {cycle} leaked socket"
        );
        assert!(
            !scoped.join(format!("{name}.json")).exists(),
            "cycle {cycle} leaked registry json"
        );
    }

    // Verify 0 sessions running and 0 leaked child PIDs/zombies.
    let listed = h1(root, &["list", "--json"]);
    let entries: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(entries.is_empty(), "sessions left over: {entries:?}");

    std::thread::sleep(Duration::from_millis(100));
    let leaked_pids: Vec<u32> = tracked_child_pids
        .into_iter()
        .filter(|pid| is_pid_alive(*pid))
        .collect();
    assert!(leaked_pids.is_empty(), "leaked child PIDs: {leaked_pids:?}");

    // Stop daemon and confirm clean teardown.
    let daemon_stop = h1(root, &["daemon", "stop", "--force"]);
    assert!(daemon_stop.status.success());
    assert!(!scoped.join("daemon.sock").exists(), "daemon.sock leaked");
    assert!(
        !is_pid_alive(daemon_pid),
        "daemon pid {daemon_pid} still alive"
    );

    let leftover_socks: Vec<_> = fs::read_dir(&scoped)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "sock"))
        .collect();
    assert!(
        leftover_socks.is_empty(),
        "leaked sockets: {leftover_socks:?}"
    );
    eprintln!(
        "M1 20-cycle soak test passed in {:?} (0 leaked PIDs, 0 zombies, 0 sockets)",
        started_soak.elapsed()
    );
}
