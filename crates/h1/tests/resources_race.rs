//! Concurrent port-claim races with the real binary: one fixed port
//! claimed by 8 runs, and 8 concurrent free-port allocations.
#![cfg(unix)]

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

const SCOPE: &str = "resources-race-test";

fn scoped_dir(root: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    SCOPE.hash(&mut hasher);
    root.join("scopes")
        .join(format!("{:016x}", hasher.finish()))
}
use std::process::Command;

fn run_h1(h1_dir: &Path, cfg: &Path, home: &Path, args: &[String]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_h1"))
        .args(args)
        .env("H1_DIR", h1_dir)
        .env("H1_SCOPE", SCOPE)
        .env_remove("H1_PARENT_SCOPE")
        .env("H1_CONFIG_DIR", cfg)
        .env("H1_HOME", home)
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
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run_h1(
            self.h1_dir.path(),
            self.cfg.path(),
            self.home.path(),
            &owned,
        )
    }

    fn release_all(&self) {
        let _ = self.h1(&["release"]);
    }

    fn resources_json(&self) -> String {
        fs::read_to_string(scoped_dir(self.h1_dir.path()).join("resources.json"))
            .unwrap_or_default()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = run_h1(
            self.h1_dir.path(),
            self.cfg.path(),
            self.home.path(),
            &["release".to_string()],
        );
    }
}

#[test]
fn eight_runs_claiming_one_fixed_port_exactly_one_succeeds() {
    let sb = Sandbox::new();
    let dir: PathBuf = sb.h1_dir.path().to_path_buf();
    let cfg: PathBuf = sb.cfg.path().to_path_buf();
    let home: PathBuf = sb.home.path().to_path_buf();
    let results: Vec<(String, bool, String, String)> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        for i in 0..8 {
            let run = format!("race-{i}");
            let d = dir.clone();
            let c = cfg.clone();
            let h = home.clone();
            handles.push(s.spawn(move || {
                let args = vec![
                    "alloc".to_string(),
                    "port".to_string(),
                    "47123".to_string(),
                    "--run".to_string(),
                    run.clone(),
                ];
                let (ok, out, err) = run_h1(&d, &c, &h, &args);
                (run, ok, out, err)
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("thread joined"))
            .collect()
    });
    let successes: Vec<&str> = results
        .iter()
        .filter(|r| r.1)
        .map(|r| r.0.as_str())
        .collect();
    assert_eq!(
        successes.len(),
        1,
        "exactly one of 8 runs must claim port 47123, got {}: {results:?}",
        successes.len()
    );
    let text = sb.resources_json();
    assert_eq!(
        text.matches("47123").count(),
        1,
        "resources.json must list port 47123 once: {text}"
    );
    sb.release_all();
    let (ok, out, err) = sb.h1(&["resources"]);
    assert!(ok, "resources after release: {out} {err}");
    assert!(
        out.contains("no resources") || out.trim().is_empty(),
        "resources not empty after release: {out}"
    );
}

#[test]
fn eight_concurrent_ports_alloc_returns_distinct_ports_listed_once_each() {
    let sb = Sandbox::new();
    let dir: PathBuf = sb.h1_dir.path().to_path_buf();
    let cfg: PathBuf = sb.cfg.path().to_path_buf();
    let home: PathBuf = sb.home.path().to_path_buf();
    let results: Vec<(String, bool, String, String)> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        for i in 0..8 {
            let run = format!("race2-{i}");
            let d = dir.clone();
            let c = cfg.clone();
            let h = home.clone();
            handles.push(s.spawn(move || {
                let args = vec![
                    "ports".to_string(),
                    "alloc".to_string(),
                    "--run".to_string(),
                    run.clone(),
                    "--range".to_string(),
                    "47200-47209".to_string(),
                ];
                let (ok, out, err) = run_h1(&d, &c, &h, &args);
                (run, ok, out, err)
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("thread joined"))
            .collect()
    });
    let mut ports: Vec<u16> = Vec::new();
    for (run, ok, out, err) in &results {
        assert!(ok, "ports alloc for {run} failed: {out} {err}");
        let port: u16 = out.trim().parse().expect("alloc printed a port");
        assert!(
            (47200..=47209).contains(&port),
            "alloc for {run} outside range: {port}"
        );
        ports.push(port);
    }
    let distinct: HashSet<u16> = ports.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        8,
        "concurrent allocs collided: {ports:?} from {results:?}"
    );
    let text = sb.resources_json();
    for port in &ports {
        assert_eq!(
            text.matches(&port.to_string()).count(),
            1,
            "resources.json must list port {port} once: {text}"
        );
    }
    sb.release_all();
    let (ok, out, err) = sb.h1(&["resources"]);
    assert!(ok, "resources after release: {out} {err}");
    assert!(
        out.contains("no resources") || out.trim().is_empty(),
        "resources not empty after release: {out}"
    );
}

#[test]
fn release_run_a_concurrent_with_ports_alloc_run_b_keeps_b_port() {
    let sb = Sandbox::new();
    let dir: PathBuf = sb.h1_dir.path().to_path_buf();
    let cfg: PathBuf = sb.cfg.path().to_path_buf();
    let home: PathBuf = sb.home.path().to_path_buf();
    let (ok, out, err) = sb.h1(&["alloc", "port", "47300", "--run", "race3-a"]);
    assert!(ok, "alloc port 47300 for race3-a: {out} {err}");
    let (ok, out, err) = sb.h1(&["alloc", "port", "47301", "--run", "race3-b"]);
    assert!(ok, "alloc port 47301 for race3-b: {out} {err}");
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let d = dir.clone();
            let c = cfg.clone();
            let h = home.clone();
            handles.push(s.spawn(move || {
                let release_args = vec![
                    "release".to_string(),
                    "--run".to_string(),
                    "race3-a".to_string(),
                ];
                let _ = run_h1(&d, &c, &h, &release_args);
                let alloc_args = vec![
                    "ports".to_string(),
                    "alloc".to_string(),
                    "--run".to_string(),
                    "race3-b".to_string(),
                    "--range".to_string(),
                    "47310-47319".to_string(),
                ];
                let _ = run_h1(&d, &c, &h, &alloc_args);
            }));
        }
        for h in handles {
            h.join().expect("thread joined");
        }
    });
    let text = sb.resources_json();
    assert!(
        text.contains("47301"),
        "B original port 47301 must still be listed after concurrent release A / ports alloc B: {text}"
    );
    sb.release_all();
    let (ok, out, err) = sb.h1(&["resources"]);
    assert!(ok, "resources after release: {out} {err}");
    assert!(
        out.contains("no resources") || out.trim().is_empty(),
        "resources not empty after release: {out}"
    );
}

/// A holder of the registry lock that dies (here `flock(1)`, killed) frees it: the OS drops a
/// `flock` with its last descriptor, so the next claim waits while it is held and then succeeds.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_lock_holder_does_not_wedge_the_registry() {
    let sb = Sandbox::new();
    fs::create_dir_all(scoped_dir(sb.h1_dir.path())).expect("scoped dir");
    let lock = scoped_dir(sb.h1_dir.path()).join("resources.lock");
    let has_flock = Command::new("flock")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_flock {
        eprintln!("skipped: no flock(1)");
        return;
    }
    // `-o`: the lock stays with flock itself, not the `sleep` it runs, so killing it frees it.
    let mut holder = Command::new("flock")
        .arg("-o")
        .arg(&lock)
        .args(["sleep", "30"])
        .spawn()
        .expect("start flock");
    let start = std::time::Instant::now();
    while Command::new("flock")
        .args(["-n"])
        .arg(&lock)
        .arg("true")
        .status()
        .unwrap()
        .success()
    {
        assert!(start.elapsed().as_secs() < 5, "flock never took the lock");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let mut claim = Command::new(env!("CARGO_BIN_EXE_h1"))
        .args(["alloc", "--run", "R", "port", "46990"])
        .env("H1_DIR", sb.h1_dir.path())
        .env("H1_SCOPE", SCOPE)
        .env_remove("H1_PARENT_SCOPE")
        .env("H1_CONFIG_DIR", sb.cfg.path())
        .env("H1_HOME", sb.home.path())
        .env_remove("H1_STORE")
        .env_remove("H1_SOCKET")
        .env_remove("H1_NAME")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start claim");
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        claim.try_wait().unwrap().is_none(),
        "the claim must wait while the lock is held"
    );
    // The `sleep` flock started would outlive it: stop it as well.
    let sleeper = Command::new("pgrep")
        .args(["-P", &holder.id().to_string()])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    holder.kill().unwrap();
    holder.wait().unwrap();
    for pid in sleeper.split_whitespace() {
        let _ = Command::new("kill").arg(pid).status();
    }
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = claim.try_wait().unwrap() {
            break status;
        }
        assert!(
            start.elapsed().as_secs() < 5,
            "the claim stayed blocked after the holder died"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(status.success(), "the claim failed after the holder died");
    assert!(
        sb.resources_json().contains("46990"),
        "{}",
        sb.resources_json()
    );
    sb.release_all();
}
