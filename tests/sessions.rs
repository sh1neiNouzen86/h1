use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const IDS: [&str; 5] = [
    "aaaaaaaa-1111-4111-8111-111111111111",
    "bbbbbbbb-2222-4222-8222-222222222222",
    "cccccccc-3333-4333-8333-333333333333",
    "dddddddd-4444-4444-8444-444444444444",
    "eeeeeeee-5555-4555-8555-555555555555",
];

fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

struct Rig {
    base: PathBuf,
}

impl Rig {
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&self.base)
            .env("HOME", self.base.join("home"))
            .env("H1_HOME", self.base.join("h1home"))
            .env_remove("H1_UNIT")
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

#[test]
fn sessions_list_and_resume_all_agents() {
    let base = std::env::temp_dir().join(format!("h1-sessions-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let work = base.join("work");
    fs::create_dir_all(&work).unwrap();
    // The token counts must come back as they were: they are no secret.
    let line = format!(
        "{{\"cwd\":\"{}\",\"usage\":{{\"totalTokens\":1587,\"input_tokens\": 12}},\"auth\":null}}\n",
        work.display()
    );
    // run, packed name, restored name under HOME, command printed
    let cases: [(&str, String, String, String); 5] = [
        (
            "sessions-1-claude-code",
            format!("-home-kyle-proj/{}.jsonl", IDS[0]),
            format!(".claude/projects/-home-kyle-proj/{}.jsonl", IDS[0]),
            format!("claude --resume {}", IDS[0]),
        ),
        (
            "sessions-2-codex",
            format!(
                "sessions/2026/12/23/rollout-2026-12-23T10-00-00-{}.jsonl",
                IDS[1]
            ),
            format!(
                ".codex/sessions/2026/12/23/rollout-2026-12-23T10-00-00-{}.jsonl",
                IDS[1]
            ),
            format!("codex resume {}", IDS[1]),
        ),
        (
            "sessions-3-pi",
            format!("--home-kyle-proj--/2026-12-23T10-00-00_{}.jsonl", IDS[2]),
            format!(
                ".pi/agent/sessions/--home-kyle-proj--/2026-12-23T10-00-00_{}.jsonl",
                IDS[2]
            ),
            "pi --session ".into(),
        ),
        (
            "sessions-4-grok",
            format!("%2Fhome%2Fkyle%2Fproj/{}/chat.jsonl", IDS[3]),
            format!(".grok/sessions/%2Fhome%2Fkyle%2Fproj/{}/chat.jsonl", IDS[3]),
            format!("grok --resume {}", IDS[3]),
        ),
        (
            "sessions-5-antigravity",
            format!("antigravity-cli/brain/{}/transcript.jsonl", IDS[4]),
            format!(".gemini/antigravity-cli/brain/{}/transcript.jsonl", IDS[4]),
            format!("agy --conversation {}", IDS[4]),
        ),
    ];
    let rig = Rig { base: base.clone() };
    for (run, packed, _, _) in &cases {
        put(&base.join("src").join(run).join(packed), line.as_bytes());
    }
    // Extra session files, and files that are not sessions.
    put(
        &base
            .join("src/sessions-4-grok/%2Fhome%2Fkyle%2Fproj")
            .join(IDS[3])
            .join("notes.txt"),
        b"grok notes\n",
    );
    put(
        &base
            .join("src/sessions-5-antigravity/antigravity-cli/brain")
            .join(IDS[4])
            .join("summary.txt"),
        b"agy summary\n",
    );
    put(
        &base.join("src/sessions-1-claude-code/-home-kyle-proj/MEMORY.md"),
        b"memory\n",
    );
    put(&base.join("src/sessions-2-codex/config.toml"), b"x = 1\n");
    put(
        &base
            .join("src/sessions-6-memory/-home-kyle-proj")
            .join(format!("{}.jsonl", IDS[0])),
        line.as_bytes(),
    );
    put(
        &base
            .join("src/sessions-7-opencode/-home-kyle-proj")
            .join(format!("{}.jsonl", IDS[1])),
        line.as_bytes(),
    );
    for run in cases
        .iter()
        .map(|c| c.0)
        .chain(["sessions-6-memory", "sessions-7-opencode"])
    {
        let dir = base.join("src").join(run);
        rig.ok(&["logs", "import", dir.to_str().unwrap()]);
    }

    let listed = rig.ok(&["sessions"]);
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 5, "{listed}");
    for (agent, id) in ["claude-code", "codex", "pi", "grok", "antigravity"]
        .iter()
        .zip(IDS)
    {
        assert!(
            lines.iter().any(|l| l.contains(agent) && l.contains(id)),
            "{listed}"
        );
    }
    assert_eq!(rig.ok(&["sessions", "--agent", "pi"]).lines().count(), 1);

    for ((_, _, restored, command), id) in cases.iter().zip(IDS) {
        let out = rig.ok(&["resume", &id[..8], "--print"]);
        assert!(out.contains(command.as_str()), "{out}");
        assert!(out.contains(work.to_str().unwrap()), "{out}");
        assert_eq!(
            fs::read(base.join("home").join(restored)).unwrap(),
            line.as_bytes()
        );
    }
    let grok_notes = base
        .join("home/.grok/sessions/%2Fhome%2Fkyle%2Fproj")
        .join(IDS[3])
        .join("notes.txt");
    assert_eq!(fs::read(grok_notes).unwrap(), b"grok notes\n");
    let agy_summary = base
        .join("home/.gemini/antigravity-cli/brain")
        .join(IDS[4])
        .join("summary.txt");
    assert_eq!(fs::read(agy_summary).unwrap(), b"agy summary\n");

    // A second resume finds the same bytes already there.
    rig.ok(&["resume", &IDS[0][..8], "--print"]);
    // A differing file is left alone and reported.
    let pi_file = base.join("home").join(&cases[2].2);
    fs::write(&pi_file, b"different\n").unwrap();
    let out = rig.ok(&["resume", &IDS[2][..8], "--print"]);
    assert!(out.contains("left alone (differs)"), "{out}");
    assert_eq!(fs::read(&pi_file).unwrap(), b"different\n");

    let out = rig.run(&["resume", "ffffffff", "--print"]);
    assert!(!out.status.success());
    let unit = Command::new(env!("CARGO_BIN_EXE_h1"))
        .arg("sessions")
        .env("HOME", base.join("home"))
        .env("H1_HOME", base.join("h1home"))
        .env("H1_UNIT", "1")
        .output()
        .unwrap();
    assert!(!unit.status.success());
    assert!(String::from_utf8_lossy(&unit.stderr).contains("not allowed from a unit"));
    let _ = fs::remove_dir_all(&base);
}
