//! Spec 008 phase 1, acceptance A and B, with the real binary: `count` sizes a fleet from one
//! block, `${index}` pairs replicas one to one, and a false `when` removes a harness.
#![cfg(unix)]

use std::fs;
use std::process::Command;

const TEAM: &str = r#"battleplan 1
variable "workers" { type = "number" default = 3 }
variable "tier" { type = "string" default = "full" }
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
harness "lead" { kind = "h1" role = "commander" model = "system-one" open { command = ["cat"] detached = true } }
harness "worker" {
  kind = "h1"
  role = "worker"
  parent = "lead"
  model = "system-one"
  count = var.workers
  open { command = ["cat"] detached = true title = "worker ${index} of ${count}" }
}
harness "reviewer" {
  kind = "h1"
  role = "reviewer"
  parent = "worker-${index}"
  model = "system-one"
  count = var.workers
  when = var.tier == "full"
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

    /// The session names `h1 list` shows, sorted.
    fn sessions(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .h1(&["list", "--json"])
            .1
            .split("\"name\":\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next().map(str::to_owned))
            .collect();
        names.sort();
        names
    }
}

impl Drop for Lab {
    /// A failed assertion must not leave detached sessions running.
    fn drop(&mut self) {
        for name in self.sessions() {
            let _ = self.h1(&["stop", "-n", &name]);
        }
    }
}

fn labels(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn one_block_sizes_the_fleet_and_a_false_when_removes_the_reviewers() {
    let lab = Lab {
        h1_dir: tempfile::tempdir().unwrap(),
        home: tempfile::tempdir().unwrap(),
    };
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("team.bp");
    fs::write(&file, TEAM).unwrap();
    let file = file.to_str().unwrap();

    // (--var workers, --var tier, the sessions a run opens)
    let rows: [(&str, &str, Vec<String>); 4] = [
        ("1", "full", labels(&["lead", "reviewer-1", "worker-1"])),
        (
            "3",
            "full",
            labels(&[
                "lead",
                "reviewer-1",
                "reviewer-2",
                "reviewer-3",
                "worker-1",
                "worker-2",
                "worker-3",
            ]),
        ),
        ("0", "full", labels(&["lead"])),
        ("2", "lite", labels(&["lead", "worker-1", "worker-2"])),
    ];
    for (workers, tier, want) in rows {
        let vars = [format!("workers={workers}"), format!("tier={tier}")];
        let mut args = vec!["up", file, "--var", &vars[0], "--var", &vars[1]];
        // `plan` and `preview` list the same labels the run then opens.
        let mut plan_args = args.clone();
        plan_args[0] = "plan";
        let (ok, plan, err) = lab.h1(&plan_args);
        assert!(ok, "plan workers={workers} tier={tier}: {err}");
        for name in &want {
            assert!(
                plan.contains(&format!("h1 open -n {name} ")),
                "plan misses {name}: {plan}"
            );
        }
        assert_eq!(
            plan.matches("h1 open -n ").count(),
            want.len(),
            "plan lists extra sessions: {plan}"
        );

        let (ok, out, err) = lab.h1(&args);
        assert!(ok, "up workers={workers} tier={tier}: {out} {err}");
        assert_eq!(lab.sessions(), want, "workers={workers} tier={tier}");
        args[0] = "down";
        args.truncate(2);
        let (ok, out, err) = lab.h1(&args);
        assert!(ok, "down: {out} {err}");
        assert!(lab.sessions().is_empty(), "down left sessions behind");
    }

    // a harness that names a reviewer the condition removed is refused, and the message says why.
    let orphan = format!(
        "{TEAM}harness \"auditor\" {{ kind = \"h1\" role = \"auditor\" parent = \"reviewer-1\" model = \"system-one\" open {{ command = [\"cat\"] }} }}\n"
    );
    let bad = work.path().join("orphan.bp");
    fs::write(&bad, orphan).unwrap();
    let (ok, _, err) = lab.h1(&["check", bad.to_str().unwrap(), "--var", "tier=lite"]);
    assert!(
        !ok && err.contains("Parent removed by a condition") && err.contains("when"),
        "{err}"
    );
    // the same file is fine while the condition holds.
    let (ok, out, err) = lab.h1(&["check", bad.to_str().unwrap()]);
    assert!(ok, "{out} {err}");
}
