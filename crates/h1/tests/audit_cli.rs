//! `h1 audit` end to end: a `.bp` declares `owns` and `done_when`, `h1 up` records them in the run
//! manifest, and `audit` compares them with a real git working tree.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;

const TEAM: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "lead" {
  kind = "h1"
  role = "commander"
  model = "system-one"
  owns = ["docs/lead.md", "shared/**"]
  open { command = ["cat"] detached = true }
}
harness "worker" {
  kind = "h1"
  role = "worker"
  parent = "lead"
  model = "system-one"
  count = 2
  owns = ["crates/w${index}", "shared/w${index}.txt"]
  done_when = "test -f crates/w${index}/ok"
  open { command = ["cat"] detached = true }
}
team "default" { root = "lead" }
"#;

struct Lab {
    h1_dir: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Lab {
    fn h1(&self, args: &[&str]) -> (bool, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .env("H1_DIR", self.h1_dir.path())
            .env("H1_HOME", self.home.path())
            .env("H1_BIN", env!("CARGO_BIN_EXE_h1"))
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

impl Drop for Lab {
    fn drop(&mut self) {
        for name in ["lead", "worker-1", "worker-2"] {
            let _ = self.h1(&["stop", "-n", name]);
        }
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
        .args(args)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

fn write(repo: &Path, path: &str, text: &str) {
    let file = repo.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

#[test]
fn audit_names_owned_shared_and_unowned_changes_and_runs_acceptance_commands() {
    let lab = Lab {
        h1_dir: tempfile::tempdir().unwrap(),
        home: tempfile::tempdir().unwrap(),
    };
    let work = tempfile::tempdir().unwrap();
    let team = work.path().join("team.bp");
    fs::write(&team, TEAM).unwrap();
    let (ok, out, err) = lab.h1(&["up", team.to_str().unwrap()]);
    assert!(ok, "up: {out} {err}");
    // the run id is the manifest's file name; its content carries what the .bp declared.
    let manifest = fs::read_dir(lab.h1_dir.path().join("graphs"))
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|x| x == "json"))
        .expect("manifest");
    let run = manifest
        .path()
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let text = fs::read_to_string(manifest.path()).unwrap();
    assert!(
        text.contains("crates/w2") && text.contains("test -f crates/w1/ok"),
        "{text}"
    );

    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q"]);
    write(root, "README.md", "x");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "base"]);
    let audit = |extra: &[&str]| {
        let mut args = vec!["audit", "--run", &run, "--root", root.to_str().unwrap()];
        args.extend_from_slice(extra);
        lab.h1(&args)
    };

    // only owned edits: clean.
    write(root, "docs/lead.md", "a");
    write(root, "crates/w1/src/lib.rs", "b");
    write(root, "crates/w2/Cargo.toml", "c");
    let (ok, out, err) = audit(&[]);
    assert!(ok, "{out} {err}");
    assert!(
        out.contains("owned    crates/w1/src/lib.rs  (worker-1)")
            && out.contains("3 changed: 3 owned, 0 claimed"),
        "{out}"
    );

    // an edit nobody owns, and one that two harnesses claim, are both reported and fail the audit.
    write(root, "scripts/oops.sh", "d");
    write(root, "shared/w1.txt", "e");
    let (ok, out, _) = audit(&[]);
    assert!(!ok, "{out}");
    assert!(out.contains("UNOWNED  scripts/oops.sh"), "{out}");
    assert!(
        out.contains("SHARED   shared/w1.txt  (lead, worker-1)"),
        "{out}"
    );
    assert!(
        out.contains("5 changed: 3 owned, 1 claimed by more than one harness, 1 owned by none"),
        "{out}"
    );

    // acceptance commands: worker-1's passes once its file exists, worker-2's fails with the reason.
    write(root, "crates/w1/ok", "");
    let (ok, out, _) = audit(&["--accept"]);
    assert!(!ok);
    assert!(
        out.contains("pass     worker-1")
            && out.contains("FAIL     worker-2")
            && out.contains("exit 1"),
        "{out}"
    );
    // a hung command is killed at the limit instead of hanging the audit.
    let slow = TEAM.replace("test -f crates/w${index}/ok", "echo working; sleep 30");
    fs::write(&team, slow).unwrap();
    let (_, _, _) = lab.h1(&["down", team.to_str().unwrap()]);
    let (ok, out, err) = lab.h1(&["up", team.to_str().unwrap()]);
    assert!(ok, "second up: {out} {err}");
    let run2 = fs::read_dir(lab.h1_dir.path().join("graphs"))
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|x| x == "json"))
        .map(|e| e.path().file_stem().unwrap().to_string_lossy().into_owned())
        .expect("second manifest");
    let (ok, out, _) = lab.h1(&[
        "audit",
        "--run",
        &run2,
        "--root",
        root.to_str().unwrap(),
        "--accept",
        "--timeout",
        "1s",
    ]);
    assert!(
        !ok && out.contains("no end after 1s, killed") && out.contains("working"),
        "{out}"
    );
    let stray: Vec<_> = fs::read_dir(lab.h1_dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("audit-"))
        .collect();
    assert!(stray.is_empty(), "output files left behind: {stray:?}");

    // an unknown run is a clear error.
    let (ok, _, err) = lab.h1(&["audit", "--run", "nosuch"]);
    assert!(!ok && err.contains("no run named"), "{err}");
}
