#![cfg(unix)]
//! Flow test: the full credentials lifecycle through the real `h1` binary.
//!
//! `secret init` -> `secret set` (piped stdin) -> `secret get` (with and without
//! `--reveal`) -> `secret list` -> `vault status` (store provider, ready) ->
//! `secret rm`. The secret value and the passphrase must never appear in any
//! output except an explicit `get --reveal`.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const PASS: &str = "test-pass";
const SECRET: &str = "sk-test-secret-12345";
const SECRET2: &str = "sk-test-second-67890";

struct Sandbox {
    h1_dir: TempDir,
    cfg: TempDir,
    home: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            h1_dir: tempfile::tempdir().expect("h1 dir"),
            cfg: tempfile::tempdir().expect("config dir"),
            home: tempfile::tempdir().expect("h1 home"),
        }
    }

    fn run(&self, args: &[&str], stdin_input: Option<&str>) -> (bool, String, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_h1"));
        cmd.args(args)
            .env("H1_DIR", self.h1_dir.path())
            .env("H1_CONFIG_DIR", self.cfg.path())
            .env("H1_STORE_PASSPHRASE", PASS)
            .env("H1_HOME", self.home.path())
            .env("H1_BIN", env!("CARGO_BIN_EXE_h1"))
            .env_remove("H1_STORE")
            .env_remove("H1_SOCKET")
            .env_remove("H1_NAME")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stdin_input.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        let mut child = cmd.spawn().expect("run h1");
        if let Some(input) = stdin_input
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(input.as_bytes()).expect("write stdin");
        }
        let out = child.wait_with_output().expect("wait h1");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn h1(&self, args: &[&str]) -> (bool, String, String) {
        self.run(args, None)
    }
}

fn write_bp(path: &Path) {
    let text = r#"battleplan 1
defaults {
  model_policy = "system-one"
  sandbox = "local"
}
provider "anthropic" { type = "anthropic" }
model "haiku" {
  provider = "anthropic"
  id = "claude-haiku-5-5"
  capabilities = ["chat"]
}
system_one { fallback = "haiku" }
vault "main" {
  provider = "store"
  secrets  = { API_KEY = "anthropic.api_key" }
}
harness "worker" {
  kind  = "h1"
  role  = "worker"
  model = "system-one"
  open {
    command  = ["cat"]
    detached = true
    env      = { API_KEY = "${vault.main.API_KEY}" }
  }
}
team "default" {
  root = "worker"
  members = []
}
"#;
    std::fs::write(path, text).expect("write bp");
}

#[test]
fn credentials_flow_end_to_end() {
    let sb = Sandbox::new();
    let store = sb.cfg.path().join("store.age");

    // 1. init creates the store file at the default location.
    let (ok, out, err) = sb.h1(&["secret", "init"]);
    assert!(ok, "step 1: secret init failed: {out} {err}");
    assert!(
        out.contains("created"),
        "step 1: init should say created: {out}"
    );
    assert!(
        !out.contains(PASS),
        "step 1: init must not print the passphrase: {out}"
    );
    assert!(
        store.is_file(),
        "step 1: store file should exist at {}",
        store.display()
    );

    // 2. an empty value is refused and stores nothing.
    let (ok, out, err) = sb.run(&["secret", "set", "anthropic.api_key"], Some(""));
    assert!(!ok, "step 2: empty set should fail: {out} {err}");
    assert!(
        format!("{out}{err}").contains("value is empty"),
        "step 2: empty set should say the value is empty: {out} {err}"
    );
    let (ok, _, _) = sb.h1(&["secret", "get", "anthropic.api_key"]);
    assert!(!ok, "step 2: nothing should be stored after an empty set");

    // 3. set via piped stdin, then get without --reveal says it is set but never prints it.
    let (ok, out, err) = sb.run(&["secret", "set", "anthropic.api_key"], Some(SECRET));
    assert!(ok, "step 3: secret set failed: {out} {err}");
    assert!(
        out.contains("set anthropic.api_key"),
        "step 3: set should confirm the name: {out}"
    );
    assert!(
        !out.contains(SECRET),
        "step 3: set must not echo the value: {out}"
    );
    let (ok, out, err) = sb.h1(&["secret", "get", "anthropic.api_key"]);
    assert!(ok, "step 3: secret get failed: {out} {err}");
    assert!(
        out.contains("is set"),
        "step 3: get should say the key is set: {out}"
    );
    assert!(
        !out.contains(SECRET),
        "step 3: get without --reveal must not print the value: {out}"
    );
    assert!(
        !format!("{out}{err}").contains(PASS),
        "step 3: get must not print the passphrase"
    );

    // 4. get --reveal prints exactly the value; a missing key exits 1.
    let (ok, out, err) = sb.h1(&["secret", "get", "--reveal", "anthropic.api_key"]);
    assert!(ok, "step 4: secret get --reveal failed: {out} {err}");
    assert_eq!(
        out.trim(),
        SECRET,
        "step 4: --reveal should print exactly the value: {out:?}"
    );
    let (ok, out, err) = sb.h1(&["secret", "get", "anthropic.missing"]);
    assert!(
        !ok,
        "step 4: get of a missing key should exit 1: {out} {err}"
    );
    assert!(
        format!("{out}{err}").contains("is not in the store"),
        "step 4: missing key should say it is not in the store: {out} {err}"
    );

    // 5. a malformed reference is rejected.
    let (ok, out, err) = sb.h1(&["secret", "get", "nodot"]);
    assert!(!ok, "step 5: malformed reference should fail: {out} {err}");
    assert!(
        format!("{out}{err}").contains("must look like NAMESPACE.KEY"),
        "step 5: malformed reference should name the expected shape: {out} {err}"
    );

    // 6. list names the key and never prints the value; a second key joins it.
    let (ok, out, err) = sb.h1(&["secret", "list"]);
    assert!(ok, "step 6: secret list failed: {out} {err}");
    assert!(
        out.contains("anthropic.api_key"),
        "step 6: list should name the key: {out}"
    );
    assert!(
        !out.contains(SECRET),
        "step 6: list must never print a value: {out}"
    );
    let (ok, out, err) = sb.run(&["secret", "set", "other.second_key"], Some(SECRET2));
    assert!(ok, "step 6: second set failed: {out} {err}");
    let (ok, out, err) = sb.h1(&["secret", "list"]);
    assert!(ok, "step 6: second list failed: {out} {err}");
    assert!(
        out.contains("anthropic.api_key"),
        "step 6: list should still name the first key: {out}"
    );
    assert!(
        out.contains("other.second_key"),
        "step 6: list should name the second key: {out}"
    );
    assert!(
        !out.contains(SECRET) && !out.contains(SECRET2),
        "step 6: list must print no values: {out}"
    );
    let (ok, out, err) = sb.h1(&["secret", "get", "--reveal", "other.second_key"]);
    assert!(ok, "step 6: second get --reveal failed: {out} {err}");
    assert_eq!(
        out.trim(),
        SECRET2,
        "step 6: second --reveal should print its value: {out:?}"
    );

    // 7. with the secret stored, the store vault reports ready and leaks nothing.
    let work = tempfile::tempdir().expect("work dir");
    let bp = work.path().join("team.bp");
    write_bp(&bp);
    let bp_arg = bp.to_str().expect("utf-8 path");
    let (ok, out, err) = sb.h1(&["vault", "status", bp_arg]);
    assert!(ok, "step 7: vault status failed: {out} {err}");
    assert!(
        out.contains("vault main (store): ready"),
        "step 7: vault should be ready: {out}"
    );
    assert!(
        !out.contains(SECRET),
        "step 7: vault status must not print the secret: {out}"
    );
    assert!(
        !format!("{out}{err}").contains(PASS),
        "step 7: vault status must not print the passphrase"
    );

    // 8. rm removes only that key: it is gone, the other key survives.
    let (ok, out, err) = sb.h1(&["secret", "rm", "anthropic.api_key"]);
    assert!(ok, "step 8: secret rm failed: {out} {err}");
    assert!(
        out.contains("removed anthropic.api_key"),
        "step 8: rm should confirm the name: {out}"
    );
    let (ok, _, _) = sb.h1(&["secret", "get", "anthropic.api_key"]);
    assert!(!ok, "step 8: removed key should no longer be gettable");
    let (ok, out, err) = sb.h1(&["secret", "list"]);
    assert!(ok, "step 8: list after rm failed: {out} {err}");
    assert!(
        !out.contains("anthropic.api_key"),
        "step 8: list should no longer name the removed key: {out}"
    );
    assert!(
        out.contains("other.second_key"),
        "step 8: list should still name the surviving key: {out}"
    );
    let (ok, out, err) = sb.h1(&["secret", "rm", "anthropic.api_key"]);
    assert!(
        !ok,
        "step 8: removing a missing key should exit 1: {out} {err}"
    );
}

// ---- the real first-time setup: store -> team file -> running lab -> clean again ----

const LIVE_SECRET: &str = "s3cret-value-1";

/// Runs `h1 down` and `h1 gc` when dropped, so a failed assertion never leaves a lab behind.
struct Cleanup<'a> {
    sandbox: &'a Sandbox,
    team: std::path::PathBuf,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = self
            .sandbox
            .h1(&["down", self.team.to_str().unwrap_or_default()]);
        let _ = self.sandbox.h1(&["gc"]);
    }
}

fn wait_for_file(path: &Path, limit: std::time::Duration) -> Option<String> {
    let begun = std::time::Instant::now();
    while begun.elapsed() < limit {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.is_empty()
        {
            return Some(text);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

/// Every file under `roots` (explicit stack, no recursion) that contains `needle`, as paths.
fn files_containing(roots: &[&Path], skip: &[&Path], needle: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut stack: Vec<std::path::PathBuf> = roots.iter().map(|p| p.to_path_buf()).collect();
    while let Some(path) = stack.pop() {
        if skip.contains(&path.as_path()) {
            continue;
        }
        if path.is_dir() {
            stack.extend(
                std::fs::read_dir(&path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path()),
            );
        } else if let Ok(bytes) = std::fs::read(&path)
            && bytes
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        {
            found.push(path);
        }
    }
    found
}

fn nothing_runs_from(dir: &Path) -> bool {
    let begun = std::time::Instant::now();
    loop {
        let status = Command::new("pgrep")
            .args(["-f", &dir.display().to_string()])
            .output()
            .expect("pgrep");
        if status.status.code() == Some(1) {
            return true;
        }
        if begun.elapsed() > std::time::Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn fresh_setup_to_running_lab_and_back_to_clean() {
    let sb = Sandbox::new();
    let work = tempfile::tempdir().expect("work dir");
    let team = work.path().join("team.bp");
    let _cleanup = Cleanup {
        sandbox: &sb,
        team: team.clone(),
    };
    let say = |(ok, out, err): &(bool, String, String), step: &str| {
        assert!(*ok, "{step}: {out} {err}");
        assert!(
            !format!("{out}{err}").contains(LIVE_SECRET),
            "{step}: the secret leaked into output"
        );
    };

    // 1. a new store
    say(&sb.h1(&["secret", "init"]), "step 1: init");
    let store = sb.cfg.path().join("store.age");
    assert!(store.is_file(), "step 1: store.age missing");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&store).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "step 1: store.age must be private");
    }

    // 2. a secret goes in, and only --reveal gets it out
    say(
        &sb.run(&["secret", "set", "anthropic.api_key"], Some(LIVE_SECRET)),
        "step 2: set",
    );
    say(&sb.h1(&["secret", "list"]), "step 2: list");
    say(
        &sb.h1(&["secret", "get", "anthropic.api_key"]),
        "step 2: get without --reveal",
    );
    let (ok, out, _) = sb.h1(&["secret", "get", "--reveal", "anthropic.api_key"]);
    assert!(
        ok && out.trim() == LIVE_SECRET,
        "step 2: --reveal must print exactly the value: {out:?}"
    );

    // 3. a program that records what it can see, and a team that runs it with the secret
    let probe = work.path().join("probe.sh");
    let seen = work.path().join("seen.txt");
    std::fs::write(
        &probe,
        format!("#!/bin/sh\nprintf '%s|%s' \"$API_KEY\" \"${{H1_STORE_PASSPHRASE-unset}}\" > {}\nsleep 25\n", seen.display()),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let text = r#"battleplan 1
defaults {
  model_policy = "system-one"
  sandbox = "local"
}
provider "anthropic" { type = "anthropic" }
model "haiku" {
  provider = "anthropic"
  id = "claude-haiku-5-5"
  capabilities = ["chat"]
}
system_one { fallback = "haiku" }
vault "main" {
  provider = "store"
  secrets  = { API_KEY = "anthropic.api_key" }
}
harness "worker" {
  kind  = "h1"
  role  = "worker"
  model = "system-one"
  open {
    command  = ["sh", "<WORK>/probe.sh"]
    detached = true
    env      = { API_KEY = "${vault.main.API_KEY}" }
  }
}
team "default" {
  root = "worker"
  members = []
  graph = true
}
"#;
    std::fs::write(
        &team,
        text.replace("<WORK>", &work.path().display().to_string()),
    )
    .unwrap();
    let team_arg = team.to_str().unwrap();

    // 4. checking and planning never touch the secret
    for command in ["check", "plan", "preview"] {
        say(&sb.h1(&[command, team_arg]), &format!("step 4: {command}"));
    }

    // 5. up: the secret reaches the program, the passphrase does not
    let up = sb.h1(&["up", team_arg]);
    say(&up, "step 5: up");
    let content = wait_for_file(&seen, std::time::Duration::from_secs(15))
        .expect("step 5: the program never wrote seen.txt");
    assert_eq!(
        content,
        format!("{LIVE_SECRET}|unset"),
        "step 5: the program must see the secret and no passphrase"
    );

    // 6. nothing on disk holds either, in any of the three directories
    let roots = [sb.h1_dir.path(), sb.cfg.path(), sb.home.path(), work.path()];
    let only_seen = [seen.as_path()];
    for needle in [LIVE_SECRET, PASS] {
        let holders = files_containing(&roots, &only_seen, needle);
        assert!(
            holders.is_empty(),
            "step 6: {needle:?} found in {holders:?}"
        );
    }

    // 7. the run and its session are visible
    let runs = sb.h1(&["runs"]);
    say(&runs, "step 7: runs");
    assert!(
        runs.1.contains("default-"),
        "step 7: runs should list the run: {}",
        runs.1
    );
    let listed = sb.h1(&["list"]);
    assert!(
        listed.1.contains("worker"),
        "step 7: list should show the session: {}",
        listed.1
    );

    // 8. down leaves nothing behind
    say(&sb.h1(&["down", team_arg]), "step 8: down");
    assert!(
        !sb.h1(&["list"]).1.contains("worker"),
        "step 8: a session survived down"
    );
    let resources = sb.h1(&["resources"]);
    assert!(
        resources.1.contains("no resources"),
        "step 8: resources left behind: {}",
        resources.1
    );
    assert!(
        nothing_runs_from(work.path()),
        "step 8: a process from the work dir is still alive"
    );
}
