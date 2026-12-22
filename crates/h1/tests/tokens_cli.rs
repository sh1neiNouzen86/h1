//! `h1 tokens` and the guard's token limit, driven through the real binary with a fake `claude`
//! program (a script that just reads its input) and a hand-written transcript.
#![cfg(unix)]

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

use serde_json::Value;

/// Pinned scope for the lab: session state lives under
/// `H1_DIR/scopes/<hash of this key>` (see `src/scope.rs`).
const SCOPE: &str = "tokens-test";

/// A transcript with two messages. `m1` is written three times, as Claude Code does for a message
/// with several content blocks. Spent: m1 = 1 + 10, m2 = 2 + 20 + 30 cache write = 63. The cache
/// read of 1000 is shown but not counted.
const TRANSCRIPT: &str = concat!(
    r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":1,"output_tokens":10}}}"#,
    "\n",
    r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":1,"output_tokens":10}}}"#,
    "\n",
    r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":1,"output_tokens":10}}}"#,
    "\n",
    r#"{"type":"user","message":{"role":"user","content":"hello"}}"#,
    "\n",
    r#"{"type":"assistant","message":{"id":"m2","usage":{"input_tokens":2,"output_tokens":20,"cache_creation_input_tokens":30,"cache_read_input_tokens":1000}}}"#,
    "\n",
);

struct Lab {
    dir: tempfile::TempDir,
    home: tempfile::TempDir,
    claude: tempfile::TempDir,
    work: tempfile::TempDir,
    bin: PathBuf,
    sessions: Vec<String>,
}

impl Lab {
    fn new() -> Lab {
        let lab = Lab {
            dir: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            claude: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
            bin: tempfile::tempdir().unwrap().keep().join("claude"),
            sessions: Vec::new(),
        };
        fs::write(&lab.bin, "#!/bin/sh\nexec cat\n").unwrap();
        fs::set_permissions(&lab.bin, fs::Permissions::from_mode(0o755)).unwrap();
        lab
    }

    /// Per-scope session dir for the pinned scope, mirroring `scope::scope_dir`.
    fn scoped_dir(&self) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        SCOPE.hash(&mut hasher);
        self.dir
            .path()
            .join("scopes")
            .join(format!("{:016x}", hasher.finish()))
    }

    fn h1(&self, args: &[&str]) -> (bool, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .env("H1_DIR", self.dir.path())
            .env("H1_SCOPE", SCOPE)
            .env_remove("H1_PARENT_SCOPE")
            .env("H1_HOME", self.home.path())
            .env("H1_BIN", env!("CARGO_BIN_EXE_h1"))
            .env("CLAUDE_CONFIG_DIR", self.claude.path())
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

    /// Opens a detached session that hosts the fake `claude`.
    fn open_claude(&mut self, name: &str) {
        let work = self.work.path().to_str().unwrap().to_owned();
        let bin = self.bin.to_str().unwrap().to_owned();
        let (ok, out, err) =
            self.h1(&["open", "-n", name, "--cwd", &work, "--detached", "--", &bin]);
        assert!(ok, "{out} {err}");
        self.sessions.push(name.to_owned());
    }

    /// Writes the transcript where Claude Code would, for the directory the session recorded.
    fn write_transcript(&self, name: &str) {
        let record: Value = serde_json::from_slice(
            &fs::read(self.scoped_dir().join(format!("{name}.json"))).unwrap(),
        )
        .unwrap();
        let cwd = record["cwd"]
            .as_str()
            .expect("the session recorded its directory");
        let project: String = cwd
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = self.claude.path().join("projects").join(project);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("s1.jsonl"), TRANSCRIPT).unwrap();
    }
}

impl Drop for Lab {
    /// Stops what the test opened, so a failed assertion never leaks a host process.
    fn drop(&mut self) {
        for name in &self.sessions {
            let _ = self.h1(&["stop", "-n", name]);
        }
    }
}

#[test]
fn tokens_counts_a_claude_session_once_and_says_what_it_could_not_read() {
    let mut lab = Lab::new();
    lab.open_claude("tk");
    let (ok, out, err) = lab.h1(&["open", "-n", "other", "--detached", "--", "cat"]);
    assert!(ok, "{out} {err}");
    lab.sessions.push("other".to_owned());
    lab.write_transcript("tk");

    let (ok, table, err) = lab.h1(&["tokens", "--all"]);
    assert!(ok, "{err}");
    for want in [
        "      2         63",
        "not counted, no reader for the program: other (cat)",
        "s1.jsonl (tk)",
    ] {
        assert!(table.contains(want), "{want:?} missing from:\n{table}");
    }

    let (ok, json, err) = lab.h1(&["tokens", "-n", "tk", "--json"]);
    assert!(ok, "{err}");
    let json: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["total"]["spent"], 63);
    assert_eq!(json["total"]["cache_read"], 1000);
    assert_eq!(json["messages"], 2);
    assert_eq!(json["files"].as_array().unwrap().len(), 1);

    let (ok, _, err) = lab.h1(&["tokens"]);
    assert!(!ok && err.contains("say which sessions"), "{err}");
}

#[test]
fn guard_stops_re_arming_at_the_token_limit_and_not_before() {
    let mut lab = Lab::new();
    lab.open_claude("tk");
    lab.write_transcript("tk");

    // 63 spent, a limit of 1000: the guard looks, finds a healthy session and says nothing about a budget.
    let (_, out, err) = lab.h1(&["guard", "-n", "tk", "--once", "--max-tokens", "1000"]);
    assert!(
        !out.contains("budget:") && !err.contains("budget"),
        "{out} {err}"
    );

    // a limit of 63 is reached exactly: the guard leaves with a failure and the running session stays.
    let (ok, out, err) = lab.h1(&["guard", "-n", "tk", "--once", "--max-tokens", "63"]);
    assert!(!ok, "{out} {err}");
    assert!(
        out.contains("token limit 63 reached (63 used)") && out.contains("not re-arming anything"),
        "{out}"
    );
    assert!(
        lab.h1(&["list"]).1.contains("tk"),
        "the running session is left alone"
    );
    let log = fs::read_to_string(lab.scoped_dir().join("guard.log")).unwrap();
    assert!(log.contains("token limit 63 reached"), "{log}");

    // a dry run reports it too, and writes no log line of its own.
    let before = log.lines().count();
    let (ok, out, _) = lab.h1(&["guard", "-n", "tk", "--dry-run", "--max-tokens", "10"]);
    assert!(
        !ok && out.contains("token limit 10 reached (63 used)"),
        "{out}"
    );
    let after = fs::read_to_string(lab.scoped_dir().join("guard.log"))
        .unwrap()
        .lines()
        .count();
    assert_eq!(before, after);

    let (ok, _, err) = lab.h1(&["guard", "-n", "tk", "--once", "--max-tokens", "0"]);
    assert!(!ok && err.contains("max-tokens"), "{err}");
}

#[test]
fn the_runs_own_limit_comes_from_the_file_and_the_flag_overrides_it() {
    let mut lab = Lab::new();
    let bp = lab.work.path().join("team.bp");
    let text = format!(
        r#"battleplan 1
defaults {{
  model_policy = "system-one"
  sandbox = "local"
  max_tokens = 5000000
}}
provider "p" {{ type = "anthropic" }}
model "m" {{ provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }}
system_one {{ fallback = "m" }}
harness "a" {{ kind = "h1" role = "commander" model = "system-one" open {{ command = ["{}"] detached = true }} }}
team "default" {{ root = "a" members = [] }}
"#,
        lab.bin.display()
    );
    fs::write(&bp, text).unwrap();
    let file = bp.to_str().unwrap();
    let run_of = |lab: &Lab| -> String {
        let mut runs: Vec<String> = fs::read_dir(lab.dir.path().join("graphs"))
            .unwrap()
            .flatten()
            .filter_map(|e| {
                e.path()
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .collect();
        assert_eq!(runs.len(), 1, "{runs:?}");
        runs.remove(0)
    };

    let (ok, out, err) = lab.h1(&["up", file]);
    assert!(ok, "{out} {err}");
    lab.sessions.push("a".to_owned());
    let run = run_of(&lab);
    let manifest: Value = serde_json::from_slice(
        &fs::read(lab.dir.path().join("graphs").join(format!("{run}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["max_tokens"], 5_000_000);

    // under the file's limit: tokens shows it, and the guard raises no budget.
    lab.write_transcript("a");
    let (ok, table, err) = lab.h1(&["tokens", "--run", &run]);
    assert!(ok, "{err}");
    assert!(table.contains("limit 5000000: 63 spent (0%)"), "{table}");
    let (_, out, _) = lab.h1(&["guard", "--run", &run, "--once"]);
    assert!(!out.contains("budget:"), "{out}");

    // the flag on the command line wins over the manifest's limit.
    let (ok, out, _) = lab.h1(&["guard", "--run", &run, "--once", "--max-tokens", "60"]);
    assert!(
        !ok && out.contains("token limit 60 reached (63 used)"),
        "{out}"
    );
    let events = fs::read_to_string(
        lab.dir
            .path()
            .join("graphs")
            .join(format!("{run}.events.jsonl")),
    )
    .unwrap_or_default();
    assert!(
        events.contains("budget"),
        "the run's event log records the stop: {events:?}"
    );

    // `up --max-tokens` writes its own limit into a second run's manifest.
    let (ok, out, err) = lab.h1(&["down", "--run", &run]);
    assert!(ok, "{out} {err}");
    let (ok, out, err) = lab.h1(&["up", file, "--max-tokens", "42"]);
    assert!(ok, "{out} {err}");
    let newest = fs::read_dir(lab.dir.path().join("graphs"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .map(|e| fs::read(e.path()).unwrap())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .find(|m| m["max_tokens"] == 42);
    assert!(newest.is_some(), "a manifest with max_tokens 42");
}

#[test]
fn a_bad_max_tokens_in_the_file_is_an_error_with_the_line() {
    let lab = Lab::new();
    let file = lab.work.path().join("bad.bp");
    // (value, text the error must contain)
    let rows = [
        ("0", "from 1 to 1000000000000"),
        ("1.5", "from 1 to 1000000000000"),
        ("99999999999999", "from 1 to 1000000000000"),
        (r#""lots""#, "a number is required"),
    ];
    for (value, want) in rows {
        let text = format!(
            "battleplan 1\ndefaults {{\n  max_tokens = {value}\n}}\nprovider \"p\" {{ type = \"anthropic\" }}\n"
        );
        fs::write(&file, text).unwrap();
        let (ok, out, err) = lab.h1(&["check", file.to_str().unwrap()]);
        let shown = format!("{out}{err}");
        assert!(!ok && shown.contains(want), "{value}: {shown}");
    }
}
