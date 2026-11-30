#![cfg(unix)]
//! Flow test: two runs share one port range without collisions.

use std::collections::HashSet;
use std::net::TcpListener;
use std::process::Command;
use tempfile::TempDir;

struct Sandbox {
    h1_dir: TempDir,
    cfg: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            h1_dir: tempfile::tempdir().expect("h1 dir"),
            cfg: tempfile::tempdir().expect("config dir"),
        }
    }

    fn h1(&self, args: &[&str]) -> (bool, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .env("H1_DIR", self.h1_dir.path())
            .env("H1_CONFIG_DIR", self.cfg.path())
            .env_remove("H1_STORE")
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
}

fn alloc(sb: &Sandbox, run: &str, range: &str) -> u16 {
    let (ok, out, err) = sb.h1(&["ports", "alloc", "--run", run, "--range", range]);
    assert!(
        ok,
        "alloc for {run} in {range} failed: stdout={out} stderr={err}"
    );
    out.trim().parse::<u16>().expect("alloc printed a port")
}

#[test]
fn two_runs_share_a_port_range_without_collisions() {
    let sb = Sandbox::new();
    let run_a = "flow-run-a";
    let run_b = "flow-run-b";
    let mut high: u16 = 46009;
    let mut range = format!("46000-{high}");

    // 1. A and B alternate, three allocations each.
    let mut a_ports: Vec<u16> = Vec::new();
    let mut b_ports: Vec<u16> = Vec::new();
    for run in [run_a, run_b, run_a, run_b, run_a, run_b] {
        let port = alloc(&sb, run, &range);
        assert!(
            (46000..=46009).contains(&port),
            "step 1: allocated port {port} outside 46000-46009"
        );
        if run == run_a {
            a_ports.push(port);
        } else {
            b_ports.push(port);
        }
    }
    let all: HashSet<u16> = a_ports.iter().chain(&b_ports).copied().collect();
    assert_eq!(
        all.len(),
        6,
        "step 1: six allocations must be distinct: {all:?}"
    );
    assert_eq!(a_ports.len(), 3, "step 1: run A must have 3 ports");
    assert_eq!(b_ports.len(), 3, "step 1: run B must have 3 ports");

    // 2. Hold a real listener on a port in the range that is not one of the six.
    let mut listener: Option<TcpListener> = None;
    let mut listener_port: u16 = 0;
    for port in 46000..=46009 {
        if all.contains(&port) {
            continue;
        }
        if let Ok(l) = TcpListener::bind(("127.0.0.1", port)) {
            listener_port = port;
            listener = Some(l);
            break;
        }
    }
    if listener.is_none() {
        // No free port left in 46000-46009: widen to 46000-46019 for the whole test.
        high = 46019;
        range = format!("46000-{high}");
        for port in 46010..=46019 {
            if let Ok(l) = TcpListener::bind(("127.0.0.1", port)) {
                listener_port = port;
                listener = Some(l);
                break;
            }
        }
    }
    let listener = listener.expect("step 2: no free port in 46000-46019 for a listener");
    let extra_a = alloc(&sb, run_a, &range);
    assert!(
        extra_a != listener_port && !all.contains(&extra_a),
        "step 2: allocation for run A returned listener port {listener_port} or a duplicate: {extra_a}"
    );
    a_ports.push(extra_a);

    // 3. Check on the listener port: exit 1, and it names this test process.
    let (ok, out, err) = sb.h1(&["ports", "check", &listener_port.to_string()]);
    assert!(
        !ok,
        "step 3: check on listener port {listener_port} should exit 1: {out} {err}"
    );
    #[cfg(target_os = "linux")]
    assert!(
        out.contains(&std::process::id().to_string()),
        "step 3: check on listener port {listener_port} should name pid {}: {out}",
        std::process::id()
    );

    // 4. List shows all six claimed ports and both run names.
    let (ok, out, err) = sb.h1(&["ports"]);
    assert!(ok, "step 4: ports list failed: {out} {err}");
    for port in &all {
        assert!(
            out.contains(&port.to_string()),
            "step 4: ports list missing claimed port {port}: {out}"
        );
    }
    assert!(
        out.contains(run_a),
        "step 4: ports list missing {run_a}: {out}"
    );
    assert!(
        out.contains(run_b),
        "step 4: ports list missing {run_b}: {out}"
    );

    // 5. Check on one of A's ports: exit 1, mentions flow-run-a.
    let (ok, out, err) = sb.h1(&["ports", "check", &a_ports[0].to_string()]);
    assert!(
        !ok,
        "step 5: check on A's port {} should exit 1: {out} {err}",
        a_ports[0]
    );
    assert!(
        out.contains(run_a),
        "step 5: check on A's port should mention {run_a}: {out}"
    );

    // 6. Release A; B survives, A's former port is free, B can allocate again.
    let (ok, out, err) = sb.h1(&["release", "--run", run_a]);
    assert!(ok, "step 6: release {run_a} failed: {out} {err}");
    let (ok, out, err) = sb.h1(&["resources"]);
    assert!(ok, "step 6: resources failed: {out} {err}");
    for port in &b_ports {
        assert!(
            out.contains(&port.to_string()),
            "step 6: resources lost B's port {port} after releasing A: {out}"
        );
    }
    for port in &a_ports {
        assert!(
            !out.contains(&port.to_string()),
            "step 6: resources still lists A's port {port} after releasing A: {out}"
        );
    }
    let former_a = a_ports[0];
    let (ok, out, err) = sb.h1(&["ports", "check", &former_a.to_string()]);
    assert!(
        ok && out.contains("free"),
        "step 6: check on A's former port {former_a} should exit 0 (free): {out} {err}"
    );
    let new_b = alloc(&sb, run_b, &range);
    assert!(
        !b_ports.contains(&new_b),
        "step 6: new allocation for B returned a port B already held: {new_b}"
    );
    b_ports.push(new_b);

    // 7. Drop the listener, release B, registry is empty.
    drop(listener);
    let (ok, out, err) = sb.h1(&["release", "--run", run_b]);
    assert!(ok, "step 7: release {run_b} failed: {out} {err}");
    let (ok, out, err) = sb.h1(&["resources"]);
    assert!(ok, "step 7: resources failed: {out} {err}");
    assert!(
        out.contains("no resources") || out.trim().is_empty(),
        "step 7: resources should be empty after releasing B: {out}"
    );

    // 8. A single-port range: first alloc prints p, second exits 1 with empty stdout.
    let mut single: Option<u16> = None;
    for port in 46000..=46019 {
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            single = Some(port);
            break;
        }
    }
    let p = single.expect("step 8: no free port in 46000-46019");
    let single_range = format!("{p}-{p}");
    let (ok, out, err) = sb.h1(&[
        "ports",
        "alloc",
        "--run",
        "flow-run-c",
        "--range",
        &single_range,
    ]);
    assert!(
        ok,
        "step 8: first alloc in {single_range} failed: {out} {err}"
    );
    assert_eq!(
        out.trim().parse::<u16>(),
        Ok(p),
        "step 8: first alloc in {single_range} should print {p}: {out}"
    );
    let (ok, out, err) = sb.h1(&[
        "ports",
        "alloc",
        "--run",
        "flow-run-c",
        "--range",
        &single_range,
    ]);
    assert!(
        !ok,
        "step 8: second alloc in {single_range} should exit 1: {out} {err}"
    );
    assert!(
        out.is_empty(),
        "step 8: second alloc in {single_range} should have empty stdout: {out:?}"
    );
    let (ok, out, err) = sb.h1(&["release", "--run", "flow-run-c"]);
    assert!(ok, "step 8: release flow-run-c failed: {out} {err}");

    // Final: registry empty.
    let (ok, out, err) = sb.h1(&["resources"]);
    assert!(ok, "final: resources failed: {out} {err}");
    assert!(
        out.contains("no resources") || out.trim().is_empty(),
        "final: resources should be empty: {out}"
    );
}
