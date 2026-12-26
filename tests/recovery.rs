//! A run outlives a shutdown, a damaged state record, a plan that will not
//! build and a killed daemon, and no unit that was done runs again.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Scope {
    home: PathBuf,
    dir: PathBuf,
}

impl Scope {
    fn h1(&self, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&self.dir)
            .env("H1_HOME", &self.home)
            .env("H1_SCOPE", &self.dir)
            .env_remove("H1_SERVICE")
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env_remove("H1_IDLE")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (good, text) = self.h1(args);
        assert!(good, "h1 {args:?} failed: {text}");
        text
    }

    fn done(&self, unit: &str) -> bool {
        let text = self.ok(&["status"]);
        text.lines()
            .any(|l| l.starts_with(unit) && l.contains(" done "))
    }

    /// How often `unit` has been started.
    fn starts(&self, unit: &str) -> usize {
        let text = std::fs::read_to_string(self.dir.join("ran.log")).unwrap_or_default();
        text.lines().filter(|l| *l == unit).count()
    }

    fn state(&self) -> PathBuf {
        let mut scopes = std::fs::read_dir(self.home.join("scopes")).unwrap();
        scopes.next().unwrap().unwrap().path()
    }

    /// Signal the daemon and wait until it is gone.
    fn signal(&self, signal: &str) {
        let info = std::fs::read_to_string(self.state().join("daemon.json")).unwrap();
        let info: serde_json::Value = serde_json::from_str(&info).unwrap();
        let pid = info["pid"].as_u64().unwrap().to_string();
        let kill = |signal: &str| Command::new("kill").args([signal, &pid]).output();
        assert!(kill(signal).unwrap().status.success());
        wait("the daemon is gone", || {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
            let zombie = stat.is_ok_and(|s| s.contains(") Z "));
            zombie || !kill("-0").unwrap().status.success()
        });
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(25);
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn damage(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    bytes[..64].fill(b'x');
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn done_units_survive_shutdown_damage_a_broken_plan_and_down() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recovery");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("scope")).unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    let scope = Scope {
        home: base.join("home"),
        dir: base.join("scope"),
    };
    // u-1 finishes at once; u-2 waits for the file `go`.
    std::fs::write(
        scope.dir.join("t.bp"),
        "house \"h\" { run = [\"sh\", \"agent.sh\"] slots = 2 }\nproduction \"u\" { houses = [\"h\"] units = 2 brief = \"job\" stall = \"10m\" }\n",
    )
    .unwrap();
    std::fs::write(
        scope.dir.join("agent.sh"),
        "echo $H1_UNIT >> ran.log\nif [ $H1_UNIT = u-2 ]; then while [ ! -e go ]; do sleep 0.1; done; fi\nh1 done\nsleep 60\n",
    )
    .unwrap();
    scope.ok(&["up", "t.bp"]);
    wait("u-1 done and u-2 started", || {
        scope.starts("u-2") == 1 && scope.done("u-1")
    });
    // The record is written on the daemon's next tick.
    std::thread::sleep(Duration::from_millis(600));

    // A shutdown signals the daemon; the newest record file is then damaged.
    scope.signal("-TERM");
    let events = scope.state().join("events");
    let log = events.join(format!("{:020}.h1e", 1));
    damage(&log);
    let (good, report) = scope.h1(&["doctor"]);
    assert!(!good && report.contains("state record damaged"), "{report}");
    assert!(report.contains("has not ended (done: u-1)"), "{report}");
    assert!(!scope.state().join("daemon.json").exists(), "{report}");

    // The plan is gone too: the run cannot resume, and keeps what was done.
    std::fs::rename(scope.dir.join("t.bp"), scope.dir.join("away")).unwrap();
    let said = scope.ok(&["status"]);
    assert!(said.contains("could not resume"), "{said}");
    assert!(events.join(format!("{:020}.h1e.damaged", 1)).exists());
    std::fs::rename(scope.dir.join("away"), scope.dir.join("t.bp")).unwrap();
    let said = scope.ok(&["up", "t.bp"]);
    assert!(said.contains("not run again: u-1"), "{said}");
    wait("u-2 started again", || scope.starts("u-2") == 2);
    std::thread::sleep(Duration::from_millis(600));

    // A killed daemon, then `down`: nothing resumes, the next `up` still skips.
    scope.signal("-KILL");
    let said = scope.ok(&["down"]);
    assert!(said.contains("will not resume by itself"), "{said}");
    let (_, said) = scope.h1(&["status"]);
    assert!(said.contains("nothing is running"), "{said}");
    std::fs::write(scope.dir.join("go"), "").unwrap();
    scope.ok(&["up", "t.bp"]);
    wait("u-2 done", || scope.done("u-2"));
    scope.ok(&["down"]);
    assert_eq!(scope.starts("u-1"), 1, "a done unit ran again");
    assert_eq!(scope.starts("u-2"), 3);
}

mod services {
    //! Suite 3: service start order, health and restart, with real processes.

    use h1::env::Vars;
    use h1::mux::{Mux, MuxMsg};
    use h1::plan::{Input, build};
    use h1::run::{Probed, Run};
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    enum Msg {
        Mux(MuxMsg),
        Probe(Probed),
    }

    struct Rig {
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
            Rig { mux, run, inbox }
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
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr)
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
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map_or(true, |s| s.contains(") Z "))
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
}
