//! Crash and idempotency tests with the real binary: down twice,
//! run isolation on release, and no double port claim.
#![cfg(unix)]

use std::fs;
use std::process::Command;

const TEAM: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "lead" { kind = "h1" role = "commander" model = "system-one" open { command = ["cat"] detached = true } }
team "default" { root = "lead" }
"#;

struct Sandbox {
    h1_dir: tempfile::TempDir,
    cfg: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            h1_dir: tempfile::tempdir().expect("h1 dir"),
            cfg: tempfile::tempdir().expect("config dir"),
            home: tempfile::tempdir().expect("home dir"),
        }
    }

    fn h1(&self, args: &[&str]) -> (bool, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .env("H1_DIR", self.h1_dir.path())
            .env("H1_CONFIG_DIR", self.cfg.path())
            .env("H1_HOME", self.home.path())
            .env("H1_BIN", env!("CARGO_BIN_EXE_h1"))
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

    fn has_lead(&self) -> bool {
        self.h1(&["list"]).1.contains("lead")
    }

    fn alloc(&self, run: &str, range: &str) -> u16 {
        let (ok, out, err) = self.h1(&["ports", "alloc", "--run", run, "--range", range]);
        assert!(
            ok,
            "alloc for {run} in {range} failed: stdout={out} stderr={err}"
        );
        out.trim().parse::<u16>().expect("alloc printed a port")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for name in ["lead", "old-lead", "new-lead", "fresh-lead"] {
            let _ = self.h1(&["stop", "-n", name]);
        }
        let _ = self.h1(&["release"]);
    }
}

#[test]
fn down_twice_is_success() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("team.bp");
    fs::write(&file, TEAM).unwrap();
    let file = file.to_str().unwrap();
    let (ok, out, err) = sb.h1(&["up", file]);
    assert!(ok, "up: {out} {err}");
    assert!(sb.has_lead(), "up left no lead session");
    let (ok, out, err) = sb.h1(&["down", file]);
    assert!(ok, "first down: {out} {err}");
    assert!(!sb.has_lead(), "first down left lead behind");
    let (ok, out, err) = sb.h1(&["down", file]);
    assert!(ok, "second down: {out} {err}");
    assert!(!sb.has_lead(), "second down left lead behind");
}

#[test]
fn repeated_down_does_not_stop_an_older_run_from_the_same_file() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("team.bp");
    fs::write(&file, TEAM).unwrap();
    let file = file.to_str().unwrap();
    let (ok, out, err) = sb.h1(&["up", file, "--prefix", "old"]);
    assert!(ok, "first up: {out} {err}");
    let old_run = out.split_whitespace().nth(1).unwrap().to_string();
    let (ok, out, err) = sb.h1(&["up", file, "--prefix", "new"]);
    assert!(ok, "second up: {out} {err}");
    let new_run = out.split_whitespace().nth(1).unwrap().to_string();
    let (ok, out, err) = sb.h1(&["down", file, "--purge"]);
    assert!(ok, "first down: {out} {err}");
    let (ok, out, err) = sb.h1(&["down", file]);
    assert!(ok, "repeat down: {out} {err}");
    let (ok, out, err) = sb.h1(&["down", "--run", &new_run]);
    assert!(ok, "repeat down by id: {out} {err}");
    let (_, sessions, _) = sb.h1(&["list"]);
    assert!(
        sessions.contains("old-lead"),
        "older run stopped: {sessions}"
    );
    assert!(
        !sessions.contains("new-lead"),
        "newer run remains: {sessions}"
    );
    let (ok, out, err) = sb.h1(&["up", file, "--prefix", "fresh"]);
    assert!(ok, "new up: {out} {err}");
    let (ok, out, err) = sb.h1(&["down", file]);
    assert!(ok, "down newly started run: {out} {err}");
    let (_, sessions, _) = sb.h1(&["list"]);
    assert!(
        sessions.contains("old-lead"),
        "older run stopped: {sessions}"
    );
    assert!(
        !sessions.contains("fresh-lead"),
        "new run remains: {sessions}"
    );
    let (ok, out, err) = sb.h1(&["down", "--run", &old_run]);
    assert!(ok, "down older run by id: {out} {err}");
    let (ok, _, _) = sb.h1(&["down", "--run", "not-a-real-run"]);
    assert!(!ok, "unknown run must remain an error");
}

#[test]
fn run_a_cannot_release_run_b() {
    let sb = Sandbox::new();
    let a = sb.alloc("crash-a", "46000-46009");
    let b = sb.alloc("crash-b", "46000-46009");
    assert_ne!(a, b, "runs A and B claimed the same port {a}");
    let (ok, out, err) = sb.h1(&["release", "--run", "crash-a"]);
    assert!(ok, "release crash-a: {out} {err}");
    let (ok, out, err) = sb.h1(&["resources"]);
    assert!(ok, "resources: {out} {err}");
    assert!(
        out.contains(&b.to_string()),
        "resources lost run B port {b}: {out}"
    );
    assert!(
        !out.contains(&a.to_string()),
        "resources still lists run A port {a}: {out}"
    );
    let (ok, out, err) = sb.h1(&["release", "--run", "crash-b"]);
    assert!(ok, "release crash-b: {out} {err}");
}

#[test]
fn two_port_claims_in_one_range_do_not_collide() {
    let sb = Sandbox::new();
    let p1 = sb.alloc("crash-d", "46000-46009");
    let p2 = sb.alloc("crash-e", "46000-46009");
    assert_ne!(p1, p2, "two claims in one range collided on {p1}");
    assert!((46000..=46009).contains(&p1), "claim {p1} outside range");
    assert!((46000..=46009).contains(&p2), "claim {p2} outside range");
    let (ok, _out, err) = sb.h1(&["alloc", "port", &p1.to_string(), "--run", "crash-e"]);
    assert!(!ok, "double claim of {p1} by crash-e must fail: {err}");
    let (ok, out, err) = sb.h1(&["ports", "check", &p1.to_string()]);
    assert!(
        !ok && out.contains("crash-d"),
        "check on {p1} should name crash-d: {out} {err}"
    );
    let _ = sb.h1(&["release", "--run", "crash-d"]);
    let _ = sb.h1(&["release", "--run", "crash-e"]);
}

#[test]
fn down_releases_what_the_run_claimed() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("team.bp");
    fs::write(&file, TEAM).unwrap();
    let file = file.to_str().unwrap();
    let (ok, out, err) = sb.h1(&["up", file]);
    assert!(ok, "up: {out} {err}");
    let run = out.split_whitespace().nth(1).unwrap().trim_end_matches(':');
    let port = sb.alloc(run, "46900-46949");
    let (_, listed, _) = sb.h1(&["resources", "--run", run]);
    assert!(
        listed.contains(&port.to_string()),
        "claim missing: {listed}"
    );
    let (ok, out, err) = sb.h1(&["down", file]);
    assert!(ok, "down: {out} {err}");
    assert!(
        out.contains(&format!("released port {port}")),
        "down did not report the release: {out}"
    );
    let (_, listed, _) = sb.h1(&["resources", "--run", run]);
    assert!(
        !listed.contains(&port.to_string()),
        "down left the run's port claimed: {listed}"
    );
}

/// Start `up` on a team whose setup claims a port and then runs a slow host command, and kill
/// it while that command runs. Returns the file the command wrote its pid to.
fn kill_up_mid_setup(sb: &Sandbox, work: &std::path::Path) -> std::path::PathBuf {
    let slow = work.join("slow.bp");
    let pidfile = work.join("run-step.pid");
    fs::write(
        &slow,
        r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "slowpoke" {
  kind = "h1" role = "worker" model = "system-one"
  setup {
    alloc "port" { range = "46700-46749" env = "HTTP_PORT" }
    run { command = ["sh", "-c", "echo $$ > PIDFILE; exec sleep 30"] }
  }
  open { command = ["cat"] detached = true }
}
team "default" { root = "slowpoke" }
"#
        .replace("PIDFILE", pidfile.to_str().unwrap()),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_h1"))
        .args(["up", slow.to_str().unwrap()])
        .env("H1_DIR", sb.h1_dir.path())
        .env("H1_CONFIG_DIR", sb.cfg.path())
        .env("H1_HOME", sb.home.path())
        .env("H1_BIN", env!("CARGO_BIN_EXE_h1"))
        .env_remove("H1_STORE")
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !sb.h1(&["resources"]).1.contains("port 467") || !pidfile.exists() {
        assert!(
            start.elapsed().as_secs() < 10,
            "setup never claimed its port and started its run step"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        sb.h1(&["resources"]).1.contains("port 467"),
        "claim should outlive the kill"
    );
    pidfile
}

#[test]
fn killed_up_is_rolled_back_by_the_next_up() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let pidfile = kill_up_mid_setup(&sb, work.path());
    // As if the kill landed after a tmp directory was created but before h1 recorded it.
    let (_, runs, _) = sb.h1(&["runs"]);
    let killed_run = runs
        .lines()
        .find_map(|l| {
            l.split_whitespace()
                .next()
                .filter(|w| w.starts_with("default-"))
        })
        .unwrap_or_else(|| panic!("no killed run listed: {runs}"))
        .to_string();
    let run_dir = sb.home.path().join("runs").join(&killed_run);
    let orphan = work.path().join("orphan");
    fs::create_dir(&orphan).unwrap();
    let record =
        h1::battleplan::journal::begin(&run_dir, &killed_run, "tmp", orphan.to_str().unwrap())
            .unwrap();
    h1::battleplan::journal::mark(
        &run_dir,
        &record.id,
        h1::battleplan::journal::State::Allocating,
    )
    .unwrap();
    let file = work.path().join("team.bp");
    fs::write(&file, TEAM).unwrap();
    let (ok, out, err) = sb.h1(&["up", file.to_str().unwrap()]);
    assert!(ok, "next up: {out} {err}");
    assert!(out.contains("recovered interrupted run"), "{out}");
    assert!(out.contains("removed unrecorded tmp"), "{out}");
    assert!(out.contains("stopped unrecorded proc"), "{out}");
    let pid = fs::read_to_string(&pidfile).unwrap().trim().to_string();
    assert!(
        process_gone_within(&pid, 5),
        "the run step's process {pid} survived the recovery"
    );
    assert!(!orphan.exists(), "the unrecorded directory was left behind");
    assert!(
        h1::battleplan::journal::reconcile_run(&run_dir, &killed_run).is_empty(),
        "every journal record of the killed run must end released"
    );
    let (_, claims, _) = sb.h1(&["resources"]);
    assert!(
        !claims.contains("port 467"),
        "stale port not released: {claims}"
    );
    let (_, runs, _) = sb.h1(&["runs"]);
    assert_eq!(
        runs.lines().filter(|l| l.starts_with("default-")).count(),
        1,
        "only the new run remains: {runs}"
    );
    let (ok, out, err) = sb.h1(&["down", file.to_str().unwrap()]);
    assert!(ok, "down: {out} {err}");
}

#[test]
fn commander_down_stops_its_children_and_leaves_the_other_run() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("tree.bp");
    fs::write(
        &file,
        r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "boss" { kind = "h1" role = "commander" model = "system-one" open { command = ["cat"] detached = true } }
harness "hand" { kind = "h1" role = "worker" parent = "boss" model = "system-one" open { command = ["cat"] detached = true } }
team "default" { root = "boss" }
"#,
    )
    .unwrap();
    let file = file.to_str().unwrap();
    let (ok, out, err) = sb.h1(&["up", file, "--prefix", "a"]);
    assert!(ok, "up a: {out} {err}");
    let run_a = out.split_whitespace().nth(1).unwrap().to_string();
    let (ok, out, err) = sb.h1(&["up", file, "--prefix", "b"]);
    assert!(ok, "up b: {out} {err}");
    let a_port = sb.alloc(&run_a, "46650-46699");
    let (ok, out, err) = sb.h1(&["down", "--run", &run_a]);
    assert!(ok, "down a: {out} {err}");
    let (_, list, _) = sb.h1(&["list"]);
    assert!(
        !list.contains("a-boss") && !list.contains("a-hand"),
        "run a left: {list}"
    );
    assert!(
        list.contains("b-boss") && list.contains("b-hand"),
        "run b touched: {list}"
    );
    assert!(
        !sb.h1(&["resources"]).1.contains(&a_port.to_string()),
        "run a's claim left"
    );
    let (ok, out, err) = sb.h1(&["down", file]);
    assert!(ok, "down b: {out} {err}");
    for name in ["b-boss", "b-hand"] {
        let _ = sb.h1(&["stop", "-n", name]);
    }
}

fn alive(pid: &str) -> bool {
    // A zombie is dead but still answers `kill -0` until its parent reaps it; under a
    // container init that does not reap orphans (act) that is forever, so on Linux the
    // /proc state is the truth and `kill -0` is only the fallback elsewhere.
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some(state) = stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.split_whitespace().next())
    {
        return !matches!(state, "Z" | "X" | "x");
    }
    Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn process_gone_within(pid: &str, secs: u64) -> bool {
    let start = std::time::Instant::now();
    while alive(pid) {
        if start.elapsed().as_secs() >= secs {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    true
}

#[test]
fn doctor_and_reap_also_recover_a_killed_up() {
    for command in [&["doctor"][..], &["reap", "--all"][..]] {
        let sb = Sandbox::new();
        let work = tempfile::tempdir().unwrap();
        let pidfile = kill_up_mid_setup(&sb, work.path());
        let (_, out, err) = sb.h1(command);
        assert!(
            out.contains("recovered interrupted run"),
            "{command:?} did not recover: {out} {err}"
        );
        let pid = fs::read_to_string(&pidfile).unwrap();
        assert!(
            process_gone_within(pid.trim(), 5),
            "{command:?} left the run step running"
        );
        let (_, claims, _) = sb.h1(&["resources"]);
        assert!(!claims.contains("port 467"), "{command:?}: {claims}");
    }
}
