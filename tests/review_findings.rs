//! Regressions for the bugs found in the review of the rebuild branch.

use h1::env::Vars;
use h1::mux::{Mux, MuxMsg};
use h1::plan::{Input, build};
use h1::run::{Probed, Run};
use h1::units::State;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

enum Msg {
    Mux(MuxMsg),
    Probe(Probed),
}

/// Run a plan of shell units until it is finished, or 15 s have passed.
fn drive(name: &str, agent: &str, bp: &str) -> (Run, PathBuf) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("findings-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = format!(
        "defaults {{ spawn_every = \"50ms\" }}\nhouse \"shell\" {{ run = [\"sh\", \"agent.sh\"] slots = 5 }}\n{bp}"
    );
    let process = Vars::from([("PATH".into(), "/usr/bin:/bin".into())]);
    let (plan, _) = build(Input {
        file: &dir.join("t.bp"),
        text: &bp,
        scope: &dir,
        process: &process,
        vars: &Vars::new(),
        probe: false,
    })
    .unwrap();
    let (tx, inbox) = channel();
    let tx = Arc::new(Mutex::new(tx));
    let to_mux = tx.clone();
    let mut mux = Mux::new(Arc::new(move |m| {
        let _ = to_mux.lock().unwrap().send(Msg::Mux(m));
    }));
    let mut run = Run::new(
        plan,
        dir.join("units"),
        Arc::new(move |p| {
            let _ = tx.lock().unwrap().send(Msg::Probe(p));
        }),
    );
    let end = Instant::now() + Duration::from_secs(15);
    while !run.units.finished() && Instant::now() < end {
        match inbox.recv_timeout(Duration::from_millis(30)) {
            Ok(Msg::Mux(m)) => mux.handle(m),
            Ok(Msg::Probe(p)) => run.probed(&mut mux, p),
            Err(_) => {}
        }
        run.tick(&mut mux);
        mux.tick();
    }
    mux.kill_all();
    (run, dir)
}

fn state_of(run: &Run, name: &str) -> State {
    let unit = run.units.list.iter().find(|u| u.name == name);
    unit.unwrap_or_else(|| panic!("no unit {name}")).state
}

#[test]
fn a_failed_dependency_does_not_fail_the_observer() {
    let (run, _) = drive(
        "observer-dep",
        r#"case "$H1_UNIT" in
             observer-*) echo yes > units/$H1_UNIT.answer ;;
             *) exit 0 ;;
           esac"#,
        r#"observer { house = "shell" question = "Met?" rounds = 1 }
           production "a" { houses = ["shell"] units = 1 respawn = 0 brief = "a" done = "file:never-a" }
           production "b" { houses = ["shell"] units = 1 after = ["a"] brief = "b" done = "file:never-b" }"#,
    );
    assert_eq!(state_of(&run, "observer-ask-1"), State::Done);
    assert_eq!(run.units.met, Some(true));
}

#[test]
fn a_failed_first_line_does_not_hang_a_validating_observer() {
    let (run, _) = drive(
        "validate-failed",
        "exit 0",
        r#"observer { house = "shell" question = "Met?" rounds = 1 validate = "Would it fail?" }
           production "a" { houses = ["shell"] units = 1 respawn = 0 brief = "a" done = "file:never-a" }
           production "b" { houses = ["shell"] units = 1 after = ["a"] brief = "b" done = "file:never-b" }"#,
    );
    assert!(run.units.finished(), "the run never ends");
    assert_eq!(run.units.met, Some(false));
}

#[test]
fn a_respawn_is_told_why_the_last_unit_was_lost() {
    let (run, dir) = drive(
        "lost-reason",
        r#"if [ -e first ]; then echo ok > out; else echo x > first; fi"#,
        r#"production "a" { houses = ["shell"] units = 1 respawn = 1 brief = "a" done = "file:out" }"#,
    );
    assert_eq!(state_of(&run, "a-1"), State::Done);
    let brief = std::fs::read_to_string(dir.join("units/a-1.2/brief")).unwrap();
    assert!(brief.contains("before it was done"), "{brief}");
    assert!(!brief.contains("waiting:"), "{brief}");
}

#[test]
fn a_reused_unit_folder_does_not_lend_an_old_session() {
    let (run, dir) = drive(
        "reused-folder",
        r#"case "$H1_UNIT" in
             observer-ask-1) echo no > units/$H1_UNIT.answer ;;
             observer-ask-2) echo yes > units/$H1_UNIT.answer ;;
             *) [ -e "$H1_UNIT_DIR/session/turn.jsonl" ] && echo stale >> stale
                mkdir -p "$H1_UNIT_DIR/session"
                echo '{}' > "$H1_UNIT_DIR/session/turn.jsonl"
                echo run >> runs; echo ok > out-$(wc -l < runs | tr -d " ") ;;
           esac"#,
        r#"observer { house = "shell" question = "Met?" rounds = 2 }
           production "a" { houses = ["shell"] units = 1 brief = "a" done = "file:out-${round}" }"#,
    );
    assert_eq!(run.units.met, Some(true));
    let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 2, "the post ran once per round");
    assert!(!dir.join("stale").exists(), "the old session was reused");
}

#[cfg(unix)]
#[test]
fn cli_restore_checks_first_and_prints_a_command_that_works() {
    use h1::versions::{GitVersions, Paths, Versions, Who};
    use std::process::Command;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("findings-cli-restore");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("scope/.git")).unwrap();
    std::fs::create_dir_all(dir.join("scope/sub")).unwrap();
    let scope = std::fs::canonicalize(dir.join("scope")).unwrap();
    let hash = h1::scope::fnv(scope.as_os_str().as_encoded_bytes());
    let state = dir.join(format!("home/scopes/scope-{hash:016x}"));
    let store = GitVersions::new(&scope, &state, Vec::new()).unwrap();
    std::fs::write(scope.join("a.txt"), "one\n").unwrap();
    let start = store
        .snapshot(&Who::new("u", 1), Paths::All, "start")
        .unwrap();
    let added = scope.join("it's new.txt");
    std::fs::write(&added, "new\n").unwrap();

    let run = |program: &str, args: &[&str]| {
        let h1 = PathBuf::from(env!("CARGO_BIN_EXE_h1"));
        let path = format!("{}:/usr/bin:/bin", h1.parent().unwrap().display());
        let out = Command::new(program)
            .args(args)
            .current_dir(scope.join("sub"))
            .env_clear()
            .env("PATH", path)
            .env("HOME", &dir)
            .env("H1_HOME", dir.join("home"))
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    };
    let h1 = env!("CARGO_BIN_EXE_h1");

    let (ok, _) = run(h1, &["restore", "0000000000"]);
    assert!(!ok);
    let (ok, _) = run(h1, &["restore", &start.0, "--", "../../outside"]);
    assert!(!ok);
    let log = store.log(&Who::new("", 0)).unwrap();
    assert_eq!(log.len(), 1, "a refused restore left a version behind");

    let (ok, out) = run(h1, &["restore", &start.0]);
    assert!(ok, "{out}");
    let command = out.lines().find(|l| l.starts_with("  h1 restore")).unwrap();
    let (ok, out) = run("/bin/sh", &["-c", command]);
    assert!(ok, "{out}");
    assert!(!added.exists(), "the printed command missed: {command}");
}
