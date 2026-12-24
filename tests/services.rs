//! Suite 3: service start order, health and restart, with real processes.

use h1::env::Vars;
use h1::mux::{Mux, MuxMsg};
use h1::plan::{Input, build};
use h1::run::{Probed, Run};
use h1::services::State;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

enum Msg {
    Mux(MuxMsg),
    Probe(Probed),
}

struct Rig {
    dir: PathBuf,
    mux: Mux,
    run: Run,
    inbox: Receiver<Msg>,
}

impl Rig {
    fn new(name: &str, bp: &str) -> Rig {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("svc-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let process = Vars::from([("PATH".into(), "/usr/bin:/bin".into())]);
        let (plan, _) = build(Input {
            file: &dir.join("t.bp"),
            text: bp,
            scope: &dir,
            process: &process,
            vars: &Vars::new(),
            probe: false,
        })
        .unwrap();
        let (tx, inbox) = channel();
        let tx = Arc::new(Mutex::new(tx));
        let to_mux = tx.clone();
        let mux = Mux::new(Arc::new(move |m| {
            let _ = to_mux.lock().unwrap().send(Msg::Mux(m));
        }));
        let run = Run::new(
            plan,
            dir.join("units"),
            Arc::new(move |p| {
                let _ = tx.lock().unwrap().send(Msg::Probe(p));
            }),
        );
        Rig {
            dir,
            mux,
            run,
            inbox,
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Rig) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(
                Instant::now() < end,
                "never: {what}; {:#?}",
                self.mux.bus.since(0).events
            );
            match self.inbox.recv_timeout(Duration::from_millis(30)) {
                Ok(Msg::Mux(m)) => self.mux.handle(m),
                Ok(Msg::Probe(p)) => self.run.probed(&mut self.mux, p),
                Err(_) => {}
            }
            self.run.tick(&mut self.mux);
            self.mux.tick();
        }
    }

    fn state(&self, name: &str) -> State {
        let list = &self.run.services.list;
        list.iter().find(|s| s.name == name).unwrap().state
    }

    fn events(&self, kind: &str) -> Vec<String> {
        let all = self.mux.bus.since(0).events;
        all.iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.pane.clone())
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.mux.kill_all();
    }
}

#[test]
fn starts_in_order_once_each_dependency_is_healthy() {
    let mut rig = Rig::new(
        "order",
        r#"
        production "web" {
          run = ["sh", "-c", "echo listening; sleep 60"]
          health = "log:listening"
          after = ["db"]
        }
        production "db" {
          run = ["sh", "-c", "sleep 0.4; touch up; sleep 60"]
          health = "cmd:test -f up"
          every = "100ms"
        }
        "#,
    );
    rig.until("all healthy", |r| r.run.services.all_healthy());
    let page = rig.mux.bus.since(0);
    let log: Vec<(&str, &str)> = page
        .events
        .iter()
        .map(|e| (e.kind.as_str(), e.pane.as_str()))
        .collect();
    assert_eq!(
        log,
        [
            ("spawned", "db"),
            ("healthy", "db"),
            ("spawned", "web"),
            ("healthy", "web")
        ]
    );
}

#[test]
fn restarts_with_a_cap_and_holds_back_dependents() {
    let mut rig = Rig::new(
        "cap",
        r#"
        production "crash" { run = ["sh", "-c", "exit 7"] restart = 1 }
        production "later" { run = ["sleep", "60"] after = ["crash"] }
        "#,
    );
    rig.until("gave up", |r| r.state("crash") == State::Failed);
    assert_eq!(rig.events("spawned"), ["crash", "crash"]);
    assert_eq!(rig.state("later"), State::Waiting);
    assert!(rig.run.services.list[0].note.contains("code 7"));
}

#[test]
fn a_failing_health_check_replaces_the_process() {
    let mut rig = Rig::new(
        "health",
        r#"
        production "flaky" {
          run = ["sh", "-c", "touch up; sleep 60"]
          health = "cmd:test -f up"
          every = "100ms"
        }
        "#,
    );
    rig.until("healthy", |r| r.state("flaky") == State::Healthy);
    let first = rig.run.services.list[0].pane;
    std::fs::remove_file(rig.dir.join("up")).unwrap();
    rig.until("restarted", |r| r.run.services.list[0].restarts == 1);
    rig.until("healthy again", |r| r.state("flaky") == State::Healthy);
    assert_ne!(rig.run.services.list[0].pane, first);

    // A port somebody else holds must not pass for this service's health.
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let mut rig = Rig::new(
        "port",
        &format!(r#"production "p" {{ run = ["sleep", "60"] health = "tcp:{port}" }}"#),
    );
    rig.until("refused", |r| r.state("p") == State::Failed);
    assert!(rig.events("spawned").is_empty());
}

/// The real binary: kill the daemon outright, and the next command brings the
/// plan back without leaving the old processes behind.
#[test]
fn a_killed_daemon_resumes_its_plan() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("svc-restart");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Ignores the hang-up a closing terminal sends, as some programs do.
    // And one agent that reports done, which must not be run again.
    let bp = r#"production "keep" { run = ["sh", "-c", "trap '' HUP TERM; echo $$ >> pids; sleep 60"] }
        house "h" { run = ["sh", "-c", "echo x >> won; h1 done; sleep 60", "x"] }
        production "agent" { houses = ["h"] brief = "x" }"#;
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let h1 = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env("H1_SCOPE", &dir)
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let pids = || -> Vec<String> {
        let text = std::fs::read_to_string(dir.join("pids")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    };
    // Gone, or only waiting to be reaped.
    let gone = |pid: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.contains(") Z "))
    };

    h1(&["up", "t.bp"]);
    let done = || {
        let status = h1(&["status"]);
        status
            .lines()
            .any(|l| l.starts_with("agent-1") && l.contains(" done "))
    };
    wait("the agent is done", &done);
    // The record is written on the daemon's next tick.
    std::thread::sleep(Duration::from_millis(500));
    let scopes = std::fs::read_dir(dir.join("home/scopes")).unwrap();
    let state = scopes.flatten().next().unwrap().path();
    let info = std::fs::read_to_string(state.join("daemon.json")).unwrap();
    let info: serde_json::Value = serde_json::from_str(&info).unwrap();
    let daemon = info["pid"].to_string();
    std::process::Command::new("kill")
        .args(["-9", &daemon])
        .status()
        .unwrap();
    wait("daemon gone", &|| gone(&daemon));

    let said = h1(&["status"]);
    assert!(said.contains("resuming"), "{said}");
    wait("started again", &|| pids().len() == 2);
    let old = pids()[0].clone();
    wait("orphan ended", &|| gone(&old));
    assert!(done(), "{}", h1(&["status"]));
    let ran = std::fs::read_to_string(dir.join("won")).unwrap();
    assert_eq!(ran.lines().count(), 1, "a finished unit ran again");
    h1(&["down"]);
    assert!(h1(&["status"]).contains("nothing is running"));
}

/// The real binary: kill -9 the daemon while a unit waits on `after`;
/// the next `h1 status` resumes it once, neither lost nor doubled, and
/// it runs exactly once when the dependency opens.
#[test]
fn a_killed_daemon_keeps_a_waiting_unit_once() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("svc-resume-waiting");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap();
    let bp = r#"defaults { spawn_every = "50ms" }
        production "gate" {
          run = ["sh", "-c", "while [ ! -e open ]; do sleep 0.1; done; echo up; sleep 60"]
          health = "log:up"
        }
        house "h" { run = ["sh", "-c", "echo x >> later-runs; h1 done; sleep 60", "x"] }
        production "later" { houses = ["h"] brief = "x" after = ["gate"] }"#;
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let h1 = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env_remove("H1_UNIT")
            .env_remove("H1_SCOPE")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "never: {what}; {}", h1(&["status"]));
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let later_lines = |status: &str| status.lines().filter(|l| l.starts_with("later-1")).count();
    let waiting_once = || {
        let status = h1(&["status"]);
        later_lines(&status) == 1
            && status
                .lines()
                .any(|l| l.starts_with("later-1") && l.contains(" waiting "))
    };

    h1(&["up", "t.bp"]);
    wait("the unit waits on gate", &waiting_once);
    assert!(!dir.join("later-runs").exists());
    std::thread::sleep(Duration::from_millis(500));
    let scopes = std::fs::read_dir(dir.join("home/scopes")).unwrap();
    let state = scopes.flatten().next().unwrap().path();
    let info = std::fs::read_to_string(state.join("daemon.json")).unwrap();
    let info: serde_json::Value = serde_json::from_str(&info).unwrap();
    let daemon = info["pid"].to_string();
    std::process::Command::new("kill")
        .args(["-9", &daemon])
        .status()
        .unwrap();
    let gone = |pid: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.contains(") Z "))
    };
    wait("daemon gone", &|| gone(&daemon));

    let said = h1(&["status"]);
    assert!(said.contains("resuming"), "{said}");
    wait("the waiting unit is back, once", &waiting_once);
    assert!(
        !dir.join("later-runs").exists(),
        "it ran before gate opened"
    );

    std::fs::write(dir.join("open"), "x").unwrap();
    let done_once = || {
        let status = h1(&["status"]);
        later_lines(&status) == 1
            && status
                .lines()
                .any(|l| l.starts_with("later-1") && l.contains(" done "))
    };
    wait("the unit is done, once", &done_once);
    let ran = std::fs::read_to_string(dir.join("later-runs")).unwrap();
    assert_eq!(
        ran.lines().count(),
        1,
        "the waiting unit ran more than once"
    );
    h1(&["down"]);
    assert!(h1(&["status"]).contains("nothing is running"));
}

#[test]
fn a_spell_of_health_forgives_past_restarts() {
    let mut rig = Rig::new(
        "calm",
        r#"production "a" { run = ["sh", "-c", "sleep 1; exit 1"] health = "cmd:true" every = "100ms" restart = 1 }"#,
    );
    rig.run.services.calm = Duration::from_millis(300);
    // Three restarts under a cap of one: each spell of health cleared it.
    rig.until("restarted three times", |r| {
        r.run.services.list[0].restarts >= 3
    });
    assert_ne!(rig.run.services.list[0].state, State::Failed);
    rig.mux.kill_all();
}
