//! No path that sends a terminal's screen out shows a secret, however the
//! screen broke it up. Every secret here is made up.

use h1::client::{Client, Info, info_file};
use h1::hub::look;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const WRAPPED: &str = "wrapQ7f3Kd9sLm2Xv8Bn4Tz6Hy1";
const COLOURED: &str = "huePz4Wm8Rc2Jk6Nd0Gs5Va3Qe9";
const BOXED: &str = "boxLt5Ye1Ui7Op3As9Df2Gh8Jk4";
const SCROLLED: &str = "topZx6Cv2Bn8Mq4We0Rt5Yu1Io7";

fn h1(dir: &Path, args: &[&str]) -> String {
    let secrets = [WRAPPED, COLOURED, BOXED, SCROLLED];
    let mut command = Command::new(env!("CARGO_BIN_EXE_h1"));
    command
        .args(args)
        .current_dir(dir)
        .env("H1_HOME", dir.join("home"))
        .env("H1_SCOPE", dir)
        .env_remove("H1_UNIT")
        .env_remove("H1_UNIT_TOKEN")
        .env_remove("H1_UNIT_URL")
        .env("H1_MIN_FREE_MB", "0");
    for (i, secret) in secrets.iter().enumerate() {
        command.env(format!("MADE_UP_{i}_API_TOKEN"), secret);
    }
    let out = command.output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn state_dir(dir: &Path) -> PathBuf {
    std::fs::read_dir(dir.join("home/scopes"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| info_file(p).exists())
        .unwrap()
}

/// What a reader sees once the line breaks, padding and box edges are gone.
fn squash(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '│')
        .collect()
}

#[track_caller]
fn hidden(path: &str, shown: &str, secret: &str) {
    let shown = squash(shown);
    for part in secret.as_bytes().windows(6) {
        let part = std::str::from_utf8(part).unwrap();
        assert!(!shown.contains(part), "{path} shows {part}: {shown}");
    }
}

fn rows_text(screen: &Value) -> String {
    screen
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let runs = row.as_array().unwrap().iter();
            runs.map(|r| r["t"].as_str().unwrap()).collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every way a screen leaves the daemon, for a terminal running `script`.
fn shown(name: &str, script: &str, secret: &str) {
    let dir = fresh(name);
    let script = format!("cols=$(stty size | cut -d' ' -f2); {script}; echo; echo END; sleep 60");
    let up = h1(&dir, &["run", "t", "--", "sh", "-c", &script]);
    let info: Info =
        serde_json::from_str(&std::fs::read_to_string(info_file(&state_dir(&dir))).unwrap())
            .unwrap();
    let run = info.scope.clone();
    let client = Client::from_info(info);
    let end = Instant::now() + Duration::from_secs(20);
    while !h1(&dir, &["screen", "t"]).contains("END") {
        assert!(Instant::now() < end, "nothing printed: {up}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let cli = h1(&dir, &["screen", "t"]);
    let api = client.call("screen", json!({ "name": "t" })).unwrap();
    let state = client.call("state", json!({ "screens": true })).unwrap();
    let hub = look(
        &dir.join("home"),
        "state",
        &json!({ "run": run, "screens": true }),
    )
    .unwrap();
    h1(&dir, &["down"]);
    hidden("h1 screen", &cli, secret);
    hidden("screen", api["text"].as_str().unwrap(), secret);
    hidden("state", &rows_text(&state["panes"][0]["screen"]), secret);
    hidden("hub", &rows_text(&hub["panes"][0]["screen"]), secret);
    assert!(cli.contains("<secret>"), "{cli}");
}

#[test]
fn a_secret_that_changes_colour_midway_is_masked() {
    let (a, b) = COLOURED.split_at(11);
    let script = format!("printf 'key %s\\033[31;1m%s\\033[0m' {a} {b}");
    shown("mask-colour", &script, COLOURED);
}

#[test]
fn a_secret_wrapped_by_a_program_inside_a_box_is_masked() {
    let (a, b) = BOXED.split_at(13);
    let script = format!("printf '│ key %s │\\n│     %s │' {a} {b}");
    shown("mask-box", &script, BOXED);
}

#[test]
fn the_rest_of_a_secret_whose_start_scrolled_away_is_masked() {
    let (a, b) = SCROLLED.split_at(12);
    // The first row leaves the screen; the second stays at the top.
    let script = format!(
        "rows=$(stty size | cut -d' ' -f1); printf '%s\\n%s' {a} {b}; \
         i=2; while [ $i -lt $((rows - 1)) ]; do printf '\\n.'; i=$((i+1)); done"
    );
    shown("mask-scroll", &script, SCROLLED);
}

#[test]
fn the_saved_screen_of_a_unit_is_masked() {
    let dir = fresh("mask-saved");
    let (a, b) = WRAPPED.split_at(10);
    let (c, d) = COLOURED.split_at(10);
    let bp = format!(
        r#"house "h" {{ run = ["sh", "-c", "printf '%s\\n%s\\n%s\\033[32m%s\\033[0m\\nEND' {a} {b} {c} {d}; sleep 60", "x"] }}
        production "w" {{ houses = ["h"] brief = "x" }}"#
    );
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let up = h1(&dir, &["up", "t.bp"]);
    let end = Instant::now() + Duration::from_secs(20);
    while !h1(&dir, &["screen", "w-1"]).contains("END") {
        assert!(Instant::now() < end, "nothing printed: {up}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let saved = state_dir(&dir).join("units/w-1.1/screen.txt");
    h1(&dir, &["kill", "w-1"]);
    let end = Instant::now() + Duration::from_secs(20);
    let text = loop {
        match std::fs::read_to_string(&saved) {
            Ok(text) if text.contains("END") => break text,
            _ => {
                assert!(
                    Instant::now() < end,
                    "no screen.txt: {}",
                    h1(&dir, &["status"])
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    h1(&dir, &["down"]);
    hidden("screen.txt", &text, WRAPPED);
    hidden("screen.txt", &text, COLOURED);
}

mod feed {
    //! What the canvas's feed shows of the units' sessions.

    use h1::client::{Client, Info, info_file};
    use serde_json::json;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn a_secret_cut_off_by_the_feed_is_still_masked() {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("feed-secret");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("t.bp"), "").unwrap();
        let secret = "made-up-0123456789abcdefghijklmnopqrstuvwxyz";
        let h1 = |args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_h1"))
                .args(args)
                .current_dir(&dir)
                .env("H1_HOME", dir.join("home"))
                .env("H1_SCOPE", &dir)
                .env_remove("H1_UNIT")
                .env_remove("H1_UNIT_TOKEN")
                .env_remove("H1_UNIT_URL")
                .env("H1_MIN_FREE_MB", "0")
                .env("MADE_UP_API_TOKEN", secret)
                .output()
                .unwrap()
        };
        let up = h1(&["run", "idle", "--", "sleep", "60"]);
        assert!(
            up.status.success(),
            "{}",
            String::from_utf8_lossy(&up.stderr)
        );
        let state = std::fs::read_dir(dir.join("home/scopes"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| info_file(p).exists())
            .unwrap();
        // The secret straddles both cuts: 140 for a tool call, 900 for words.
        let session = state.join("units/w-1.1/session");
        std::fs::create_dir_all(&session).unwrap();
        let line = json!({"timestamp": "2026-12-24T10:00:00Z", "message": {"role": "assistant",
        "content": [
            {"type": "text", "text": format!("{} {secret}", "a".repeat(875))},
            {"type": "toolCall", "name": "bash",
             "arguments": {"command": format!("{} {secret}", "b".repeat(110))}},
        ]}});
        std::fs::write(session.join("s.jsonl"), format!("{line}\n")).unwrap();
        let info: Info =
            serde_json::from_str(&std::fs::read_to_string(info_file(&state)).unwrap()).unwrap();
        let feed = Client::from_info(info).call("feed", json!({})).unwrap();
        h1(&["down"]);
        assert_eq!(feed["entries"].as_array().unwrap().len(), 2, "{feed}");
        assert!(!feed.to_string().contains("made-up-0123"), "{feed}");
    }
}
