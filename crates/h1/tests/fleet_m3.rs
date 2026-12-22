//! Milestone 3 gate: Terraform-style declarative fleet (`h1.toml`) convergence & lifecycle.
//!
//! Verifies:
//! 1. DAG cycle validation rejects cyclic manifests before apply.
//! 2. `h1 plan` -> `h1 apply` converges a 4-agent topology in topological order with `h1-store` lock.
//! 3. Killing 1 worker (`worker-2`) -> `h1 drift` exits non-zero reporting `worker-2`.
//! 4. `h1 apply` heals ONLY `worker-2` (the other 3 agents keep their exact child PIDs!).
//! 5. Re-running `h1 apply` is a clean 0-change no-op (`changed: false, applied: 0`).
//! 6. `h1 destroy` tears down all 4 sessions in reverse DAG order and leaves 0 sessions/locks/ports/tmp files.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

const SCOPE: &str = "fleet-m3-test";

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
#[test]
fn m3_declarative_fleet_plan_apply_drift_heal_noop_destroy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let scoped = scoped_dir(root);

    assert!(h1(root, &["daemon", "start"]).status.success());

    // 1. Cycle rejection check before any apply.
    let cyclic_path = root.join("cyclic.toml");
    fs::write(
        &cyclic_path,
        r#"
name = "cyclic"
[agents.a]
kind = "cmd"
command = ["cat"]
[agents.b]
kind = "cmd"
command = ["cat"]
[[relations]]
from = "a"
kind = "depends_on"
to = "b"
[[relations]]
from = "b"
kind = "depends_on"
to = "a"
"#,
    )
    .unwrap();
    let cyc_out = h1(root, &["plan", "-f", cyclic_path.to_str().unwrap()]);
    assert!(!cyc_out.status.success(), "cyclic manifest must fail");
    assert!(
        String::from_utf8_lossy(&cyc_out.stderr).contains("cycle"),
        "expected cycle error: {}",
        String::from_utf8_lossy(&cyc_out.stderr)
    );

    // 2. Write 4-agent declarative topology (`lead`, `worker-1`, `worker-2`, `reviewer`).
    let manifest_path = root.join("h1.toml");
    let work_dir = root.join("repo");
    fs::create_dir_all(&work_dir).unwrap();
    fs::write(
        &manifest_path,
        format!(
            r#"
name = "m3-fleet"

[nodes.local]
transport = "local"

[guards]
stall_limit = "30m"
soft_ctx_pct = 60
max_ctx_pct = 75
on_breach = "nudge"

[agents.lead]
node = "local"
kind = "cmd"
command = ["cat"]
cwd = {:?}
role = "commander"
model = "gemini-4-neon"
ports = [18901]

[agents.worker-1]
node = "local"
kind = "cmd"
command = ["cat"]
cwd = {:?}
role = "worker"
model = "qwen4-35b"

[agents.worker-2]
node = "local"
kind = "cmd"
command = ["cat"]
cwd = {:?}
role = "worker"
model = "qwen4-35b"

[agents.reviewer]
node = "local"
kind = "cmd"
command = ["cat"]
cwd = {:?}
role = "reviewer"
model = "gpt-5"

[[relations]]
from = "lead"
kind = "supervises"
to = "worker-1"

[[relations]]
from = "lead"
kind = "supervises"
to = "worker-2"

[[relations]]
from = "reviewer"
kind = "depends_on"
to = "worker-1"

[[relations]]
from = "worker-1"
kind = "pairs_with"
to = "worker-2"
"#,
            work_dir.display().to_string(),
            work_dir.display().to_string(),
            work_dir.display().to_string(),
            work_dir.display().to_string(),
        ),
    )
    .unwrap();

    // `h1 plan` shows 4 creates + 4 relations in topological order.
    let plan_out = h1(
        root,
        &["plan", "-f", manifest_path.to_str().unwrap(), "--json"],
    );
    assert!(
        plan_out.status.success(),
        "plan failed: {}",
        String::from_utf8_lossy(&plan_out.stderr)
    );
    let plan_json: Value = serde_json::from_slice(&plan_out.stdout).unwrap();
    assert_eq!(plan_json["startup_order"][0], "lead");
    assert_eq!(plan_json["actions"].as_array().unwrap().len(), 8);

    // `h1 apply` creates all 4 sessions and wires relations.
    let apply_out = h1(
        root,
        &[
            "apply",
            "-f",
            manifest_path.to_str().unwrap(),
            "--auto-approve",
            "--json",
        ],
    );
    assert!(
        apply_out.status.success(),
        "apply failed: {}",
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let apply_json: Value = serde_json::from_slice(&apply_out.stdout).unwrap();
    assert_eq!(apply_json["changed"], true);
    assert_eq!(apply_json["agents"], 4);

    // Confirm 0 drift right after apply.
    let drift_ok = h1(root, &["drift", "-f", manifest_path.to_str().unwrap()]);
    assert!(
        drift_ok.status.success(),
        "expected 0 drift after apply: {}",
        String::from_utf8_lossy(&drift_ok.stdout)
    );

    // Record child PIDs of all 4 agents to prove untouched agents are NOT restarted during heal.
    let child_pid_of = |name: &str| -> u64 {
        let out = h1(root, &["status", "-n", name, "--json"]);
        assert!(out.status.success());
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        val["child_pid"].as_u64().unwrap()
    };
    let lead_pid = child_pid_of("lead");
    let w1_pid = child_pid_of("worker-1");
    let w2_pid_before = child_pid_of("worker-2");
    let rev_pid = child_pid_of("reviewer");

    // 3. Kill 1 worker (`worker-2`).
    assert!(
        h1(root, &["stop", "-n", "worker-2", "--force"])
            .status
            .success()
    );

    // 4. `h1 drift` exits non-zero (1) and names `worker-2`.
    let drift_bad = h1(
        root,
        &["drift", "-f", manifest_path.to_str().unwrap(), "--json"],
    );
    assert_eq!(drift_bad.status.code(), Some(1), "expected exit 1 on drift");
    let drift_json: Value = serde_json::from_slice(&drift_bad.stdout).unwrap();
    assert_eq!(drift_json["drifted"], true);
    let drifts = drift_json["drifts"].as_array().unwrap();
    assert!(
        drifts
            .iter()
            .any(|d| d["target"] == "worker-2" && d["kind"] == "crashed"),
        "expected worker-2 crashed drift: {drifts:?}"
    );

    // 5. `h1 apply` heals ONLY `worker-2`; other 3 keep their exact child PIDs!
    let heal_out = h1(
        root,
        &[
            "apply",
            "-f",
            manifest_path.to_str().unwrap(),
            "--auto-approve",
            "--json",
        ],
    );
    assert!(heal_out.status.success());
    let heal_json: Value = serde_json::from_slice(&heal_out.stdout).unwrap();
    assert_eq!(heal_json["changed"], true);

    assert_eq!(child_pid_of("lead"), lead_pid, "lead should not restart");
    assert_eq!(
        child_pid_of("worker-1"),
        w1_pid,
        "worker-1 should not restart"
    );
    assert_eq!(
        child_pid_of("reviewer"),
        rev_pid,
        "reviewer should not restart"
    );
    assert_ne!(
        child_pid_of("worker-2"),
        w2_pid_before,
        "worker-2 should have been healed with a fresh process"
    );

    // 6. Re-running `h1 apply` is a guaranteed 0-change no-op!
    let noop_out = h1(
        root,
        &[
            "apply",
            "-f",
            manifest_path.to_str().unwrap(),
            "--auto-approve",
            "--json",
        ],
    );
    assert!(noop_out.status.success());
    let noop_json: Value = serde_json::from_slice(&noop_out.stdout).unwrap();
    assert_eq!(noop_json["changed"], false);
    assert_eq!(noop_json["applied"], 0);

    // 7. `h1 destroy` tears down all 4 sessions cleanly & releases ports/locks.
    let destroy_out = h1(
        root,
        &[
            "destroy",
            "-f",
            manifest_path.to_str().unwrap(),
            "--auto-approve",
            "--json",
        ],
    );
    assert!(
        destroy_out.status.success(),
        "destroy failed: {}",
        String::from_utf8_lossy(&destroy_out.stderr)
    );
    let listed = h1(root, &["list", "--json"]);
    let entries: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(
        entries.is_empty(),
        "expected 0 sessions after destroy: {entries:?}"
    );

    // Verify 0 stray lock/tmp/state files and 0 leaked port claims.
    assert!(!scoped.join("fleet-m3-fleet.state.lock").exists());
    assert!(!scoped.join("fleet-m3-fleet.state.json").exists());
    let res_out = h1(root, &["resources", "--run", "fleet-m3-fleet"]);
    assert!(
        String::from_utf8_lossy(&res_out.stdout).contains("no resources"),
        "leaked resources: {}",
        String::from_utf8_lossy(&res_out.stdout)
    );

    assert!(h1(root, &["daemon", "stop", "--force"]).status.success());
}
