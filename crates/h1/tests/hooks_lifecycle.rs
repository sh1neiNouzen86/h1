//! Spec 008 acceptance E with the real binary: a hook secret never reaches check, plan, preview,
//! up output or any file under h1's state directories. Acceptance C and D (hook execution) are
//! added with the execution milestone.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SECRET: &str = "TOPSECRET-7f3a9c-do-not-leak";

const TEAM_E: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "lead" { kind = "h1" role = "commander" model = "system-one" open { command = ["cat"] detached = true } }
harness "worker" {
  kind = "h1" role = "worker" parent = "lead" model = "system-one" count = 1
  setup { run { command = ["true"] env = { TOKEN = "TOPSECRET-7f3a9c-do-not-leak" } } }
  open { command = ["cat"] detached = true }
  mount { send { text = "hello" } }
  unmount { send { text = "bye" wait = "quiet" timeout = "60s" } }
}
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
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for name in ["lead", "worker-1", "worker-2"] {
            let _ = self.h1(&["stop", "-n", name]);
        }
        let _ = self.h1(&["release"]);
    }
}

fn write_team(work: &Path, source: &str) -> String {
    let file = work.join("team.bp");
    fs::write(&file, source).unwrap();
    file.to_str().unwrap().to_string()
}

fn files_containing(root: &Path, needle: &str, out: &mut Vec<PathBuf>) {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if fs::read_to_string(&path).is_ok_and(|text| text.contains(needle)) {
                out.push(path);
            }
        }
    }
}

#[test]
fn acceptance_e_no_secret_in_manifest_plan_preview() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let file = write_team(work.path(), TEAM_E);
    for cmd in [
        ["check", file.as_str()],
        ["plan", file.as_str()],
        ["preview", file.as_str()],
    ] {
        let (ok, out, err) = sb.h1(&cmd);
        assert!(ok, "{}: {out} {err}", cmd[0]);
        assert!(
            !out.contains(SECRET) && !err.contains(SECRET),
            "{} leaked the secret",
            cmd[0]
        );
    }
    let (ok, out, err) = sb.h1(&["up", &file]);
    assert!(ok, "up: {out} {err}");
    assert!(
        !out.contains(SECRET) && !err.contains(SECRET),
        "up leaked the secret"
    );
    let mut leaked = Vec::new();
    files_containing(sb.h1_dir.path(), SECRET, &mut leaked);
    files_containing(sb.home.path(), SECRET, &mut leaked);
    assert!(
        leaked.is_empty(),
        "secret appears in manifest/resource files: {leaked:?}"
    );
    let (ok, out, err) = sb.h1(&["down", &file]);
    assert!(ok, "down: {out} {err}");
}

const TEAM_C: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "worker" {
  kind = "h1" role = "worker" model = "system-one" count = 1
  setup { alloc "port" { range = "46950-46999" env = "HTTP_PORT" } }
  open { command = ["sh", "-c", "echo PORT=$HTTP_PORT; exec cat"] detached = true }
  mount { send { text = "mount-text-arrived" } }
  unmount { send { text = "unmount-text" wait = "quiet" timeout = "10s" } }
}
team "default" { root = "worker-1" }
"#;

const TEAM_D: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "lead" { kind = "h1" role = "commander" model = "system-one" open { command = ["cat"] detached = true } }
harness "worker" {
  kind = "h1" role = "worker" parent = "lead" model = "system-one" count = 2
  setup {
    alloc "port" { range = "46900-46949" env = "HTTP_PORT" }
    run { command = ["sh", "-c", "test ${index} -ne 2"] }
  }
  open { command = ["cat"] detached = true }
}
team "default" { root = "lead" }
"#;

impl Sandbox {
    fn sessions(&self) -> String {
        self.h1(&["list"]).1
    }
    fn claimed_ports(&self) -> String {
        self.h1(&["resources"]).1
    }
}

#[test]
fn acceptance_c_port_before_session_mount_after_and_down_unmounts() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let file = write_team(work.path(), TEAM_C);
    let (ok, out, err) = sb.h1(&["up", &file]);
    assert!(ok, "up: {out} {err}");
    let claims = sb.claimed_ports();
    let port = claims
        .split_whitespace()
        .nth(1)
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("setup claimed no port: {claims}"));
    assert!(
        (46950..=46999).contains(&port),
        "port out of range: {claims}"
    );
    let (ok, screen, err) = sb.h1(&[
        "wait",
        "-n",
        "worker-1",
        "--for",
        "mount-text-arrived",
        "--timeout",
        "20",
    ]);
    assert!(ok, "mount text never arrived: {screen} {err}");
    let (_, screen, _) = sb.h1(&["screen", "-n", "worker-1"]);
    assert!(
        screen.contains(&format!("PORT={port}")),
        "session did not see HTTP_PORT={port}: {screen}"
    );
    let (ok, out, err) = sb.h1(&["down", &file]);
    assert!(ok, "down: {out} {err}");
    assert!(
        out.contains("unmount: send to worker-1"),
        "down skipped unmount: {out}"
    );
    assert!(
        !sb.sessions().contains("worker-1"),
        "session left: {}",
        sb.sessions()
    );
    assert!(
        !sb.claimed_ports().contains(&port.to_string()),
        "port still claimed: {}",
        sb.claimed_ports()
    );
}

#[test]
fn acceptance_d_setup_failure_on_second_replica_leaves_nothing() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let file = write_team(work.path(), TEAM_D);
    let (ok, out, err) = sb.h1(&["up", &file]);
    assert!(
        !ok,
        "up must fail when setup fails on worker-2: {out} {err}"
    );
    assert!(
        err.contains("setup failed for worker-2"),
        "error names the step: {err}"
    );
    let sessions = sb.sessions();
    for name in ["lead", "worker-1", "worker-2"] {
        assert!(!sessions.contains(name), "{name} left running: {sessions}");
    }
    let claims = sb.claimed_ports();
    assert!(!claims.contains("port"), "claims left: {claims}");
    let (_, runs, _) = sb.h1(&["runs"]);
    assert!(!runs.contains("default"), "manifest left: {runs}");
}

const TEAM_WT: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "worker" {
  kind = "h1" role = "worker" model = "system-one" count = 1
  setup {
    alloc "port" { range = "46850-46899" env = "HTTP_PORT" }
    alloc "worktree" { path = "wt/worker-${index}" env = "WORKTREE" }
  }
  open { command = ["sh", "-c", "echo WT=$WORKTREE; exec cat"] cwd = "wt/worker-${index}" detached = true }
}
team "default" { root = "worker-1" }
"#;

/// `TEAM_WT` with the session's cwd made absolute: a relative `open.cwd` is relative to the caller.
fn team_wt(work: &Path) -> String {
    TEAM_WT.replace(
        r#"cwd = "wt/worker-${index}""#,
        &format!(r#"cwd = "{}/wt/worker-${{index}}""#, work.display()),
    )
}

fn git_repo(dir: &Path) {
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }
}

#[test]
fn worktree_exists_before_the_session_and_down_removes_it() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    git_repo(work.path());
    let file = write_team(work.path(), &team_wt(work.path()));
    let wt = work.path().join("wt/worker-1");
    let (ok, out, err) = sb.h1(&["up", &file]);
    assert!(ok, "up: {out} {err}");
    assert!(
        wt.join(".git").exists(),
        "worktree not created at {}",
        wt.display()
    );
    let (ok, screen, err) = sb.h1(&["wait", "-n", "worker-1", "--for", "WT=/", "--timeout", "20"]);
    assert!(ok, "session did not see WORKTREE: {screen} {err}");
    let (ok, out, err) = sb.h1(&["down", &file]);
    assert!(ok, "down: {out} {err}");
    assert!(!wt.exists(), "down left the worktree: {out}");
    let branches = Command::new("git")
        .arg("-C")
        .arg(work.path())
        .args(["branch", "--list", "h1/*"])
        .output()
        .unwrap();
    let branches = String::from_utf8_lossy(&branches.stdout);
    assert!(
        branches.contains("/worker-1"),
        "the worktree branch must survive: {branches}"
    );
    assert!(!sb.claimed_ports().contains("worktree"), "claim left");
}

#[test]
fn worktree_path_that_already_exists_is_refused_and_untouched() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    git_repo(work.path());
    let file = write_team(work.path(), &team_wt(work.path()));
    let wt = work.path().join("wt/worker-1");
    fs::create_dir_all(&wt).unwrap();
    fs::write(wt.join("mine.txt"), "not h1's").unwrap();
    let (ok, out, err) = sb.h1(&["up", &file]);
    assert!(!ok, "up must refuse a pre-existing path: {out} {err}");
    assert!(err.contains("already exists"), "{err}");
    assert!(
        wt.join("mine.txt").exists(),
        "pre-existing directory was touched"
    );
    let claims = sb.claimed_ports();
    assert!(
        !claims.contains("port") && !claims.contains("worktree"),
        "claims left: {claims}"
    );
    assert!(!sb.sessions().contains("worker-1"), "session left");
}

#[test]
fn failed_mount_rolls_the_session_back() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    let team = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "worker" {
  kind = "h1" role = "worker" model = "system-one" count = 1
  setup { alloc "port" { range = "46800-46849" env = "HTTP_PORT" } }
  open { command = ["cat"] detached = true }
  mount { relation { target = "nobody" kind = "not-a-kind" } }
}
team "default" { root = "worker-1" }
"#;
    let file = write_team(work.path(), team);
    let (ok, out, err) = sb.h1(&["up", &file]);
    assert!(!ok, "up must fail when mount fails: {out} {err}");
    assert!(err.contains("mount failed for worker-1"), "{err}");
    assert!(!sb.sessions().contains("worker-1"), "session left up");
    assert!(!sb.claimed_ports().contains("port"), "port left claimed");
}

#[test]
fn failed_open_leaks_no_port_or_worktree() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().unwrap();
    git_repo(work.path());
    let team = TEAM_WT.replace(
        r#"open { command = ["sh", "-c", "echo WT=$WORKTREE; exec cat"] cwd = "wt/worker-${index}" detached = true }"#,
        r#"open { command = ["/nonexistent/h1-test-program"] detached = true }"#,
    );
    assert_ne!(team, TEAM_WT, "fixture replacement did not apply");
    let file = write_team(work.path(), &team);
    let (ok, out, err) = sb.h1(&["up", &file]);
    assert!(!ok, "up must fail when open fails: {out} {err}");
    assert!(err.contains("open failed for worker-1"), "{err}");
    assert!(!work.path().join("wt/worker-1").exists(), "worktree leaked");
    let claims = sb.claimed_ports();
    assert!(
        !claims.contains("port") && !claims.contains("worktree"),
        "claims left: {claims}"
    );
}
