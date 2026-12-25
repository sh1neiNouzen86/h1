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
