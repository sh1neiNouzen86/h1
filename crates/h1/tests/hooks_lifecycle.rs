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
