//! Suite 5: what happens to a unit: KIA, next house, health, stall, done.

use h1::engine::{Limits, Seen, Verdict, decide};
use h1::env::Vars;
use h1::mux::{Mux, MuxMsg};
use h1::plan::{Input, build};
use h1::run::{Probed, Run};
use h1::units::State;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

enum Msg {
    Mux(MuxMsg),
    Probe(Probed),
}

/// Real processes standing in for agents: a dead house, a unit that stalls,
/// and one that is killed by hand.
#[test]
fn units_are_replaced_until_the_objective_is_met() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // u-2 and u-3 hang the first time they really run.
    let agent = r#"
        if [ "$H1_UNIT" != u-1 ] && [ ! -e tried-$H1_UNIT ]; then
          touch tried-$H1_UNIT; echo thinking; sleep 60
        fi
        sleep 0.3; echo ok > out-$H1_UNIT; echo wrote
        # u-1 leaves at once; that is still a win, not a death.
        [ "$H1_UNIT" = u-1 ] || sleep 60"#;
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "dead" { run = ["sh", "-c", "exit 1", "dead"] probe = "cmd:true" cooldown = "10m" }
        house "good" { run = ["sh", "agent.sh"] slots = 3 }
        production "gate" { run = ["sh", "-c", "sleep 0.5; echo up; sleep 60"] health = "log:up" }
        production "u" {
          houses = ["dead", "good"]
          units = 3
          queue = 2
          brief = "write out-${unit}"
          done = "file:out-${unit}"
          stall = "3s"
          after = ["gate"]
        }"#;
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
    let states: Vec<State> = run.units.list.iter().map(|u| u.state).collect();
    assert_eq!(states, [State::Waiting, State::Waiting, State::Queued]);
    let mut killed_by_hand = false;
    let end = Instant::now() + secs(40);
    while !run.units.finished() {
        assert!(
            Instant::now() < end,
            "not finished: {:#?}",
            mux.bus.since(0).events
        );
        match inbox.recv_timeout(Duration::from_millis(30)) {
            Ok(Msg::Mux(m)) => mux.handle(m),
            Ok(Msg::Probe(p)) => run.probed(&mut mux, p),
            Err(_) => {}
        }
        run.tick(&mut mux);
        mux.tick();
        let third = &run.units.list[2];
        if !killed_by_hand && third.state == State::Running && third.house == "good" {
            let id = third.pane.unwrap();
            mux.kill(id, "KIA: killed by hand");
            killed_by_hand = true;
        }
    }
    let page = mux.bus.since(0);
    let log: Vec<String> = page
        .events
        .iter()
        .map(|e| format!("{} {} {}", e.kind, e.pane, e.detail))
        .collect();
    let has = |start: &str| log.iter().any(|l| l.starts_with(start));
    assert!(
        run.units.list.iter().all(|u| u.state == State::Done),
        "{log:#?}"
    );
    assert!(
        !has("kia u-1 exited"),
        "a finished unit counted as KIA: {log:#?}"
    );
    assert!(has("house dead down: died on start"), "{log:#?}");
    // Its probe passes, but that does not cut the rest short.
    let downs = log.iter().filter(|l| l.contains("house dead down")).count();
    assert_eq!(downs, 1, "{log:#?}");
    assert!(has("kia u-2 stalled"), "{log:#?}");
    assert!(has("kia u-3 killed by hand"), "{log:#?}");
    assert!(run.units.list.iter().all(|u| u.house == "good"));
    let healthy = log.iter().position(|l| l.starts_with("healthy gate"));
    let spawned = log.iter().position(|l| l.starts_with("spawned u-"));
    assert!(
        healthy < spawned,
        "a unit spawned before the service was healthy"
    );
    assert!(
        run.units.houses.0.iter().all(|h| h.busy == 0),
        "a slot leaked"
    );
    mux.kill_all();
}

/// A nearly full disk holds new spawns without failing anything, says
/// so once, and spawning resumes by itself once space is back.
#[test]
fn low_disk_holds_spawns_until_space_is_back() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-disk");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.sh"), "echo ok > out; echo wrote; sleep 60").unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "good" { run = ["sh", "agent.sh"] }
        production "u" {
          houses = ["good"]
          units = 1
          brief = "write out"
          done = "file:out"
        }"#;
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
    // Far more free space than any disk has: the guard must hold.
    run.units.min_free_mb = 1 << 40;
    for _ in 0..20 {
        match inbox.recv_timeout(Duration::from_millis(30)) {
            Ok(Msg::Mux(m)) => mux.handle(m),
            Ok(Msg::Probe(p)) => run.probed(&mut mux, p),
            Err(_) => {}
        }
        run.tick(&mut mux);
        mux.tick();
    }
    let log: Vec<String> = mux
        .bus
        .since(0)
        .events
        .iter()
        .map(|e| format!("{} {} {}", e.kind, e.pane, e.detail))
        .collect();
    assert!(
        !log.iter().any(|l| l.starts_with("spawned")),
        "spawned despite low disk: {log:#?}"
    );
    assert_eq!(
        log.iter().filter(|l| l.starts_with("disk")).count(),
        1,
        "low disk must be said once per episode: {log:#?}"
    );
    assert!(
        !matches!(run.units.list[0].state, State::Running | State::Done),
        "held unit must wait, not fail: {:?}",
        run.units.list[0].state
    );
    // Space is back (guard off): the same unit spawns and finishes.
    run.units.min_free_mb = 0;
    let end = Instant::now() + secs(15);
    while !run.units.finished() {
        assert!(
            Instant::now() < end,
            "not finished after space returned: {:#?}",
            mux.bus.since(0).events
        );
        match inbox.recv_timeout(Duration::from_millis(30)) {
            Ok(Msg::Mux(m)) => mux.handle(m),
            Ok(Msg::Probe(p)) => run.probed(&mut mux, p),
            Err(_) => {}
        }
        run.tick(&mut mux);
        mux.tick();
    }
    assert_eq!(run.units.list[0].state, State::Done);
    mux.kill_all();
}

#[test]
fn a_prompt_waits_and_a_silent_model_moves_house() {
    let limits = Limits {
        stall: Duration::from_secs(60),
        budget: None,
        spin: 0,
        drift: 0,
        ..Limits::default()
    };
    let asked = Seen {
        prompt: Some("do you trust"),
        quiet: Duration::from_secs(60),
        ..Seen::default()
    };
    assert!(matches!(decide(&asked, &limits), Verdict::Owner(_)));
    let silent = |secs| Seen {
        silent: Some(Duration::from_secs(secs)),
        ..Seen::default()
    };
    assert_eq!(decide(&silent(600), &limits), Verdict::Keep);
    assert!(matches!(
        decide(&silent(721), &limits),
        Verdict::HouseDown(_)
    ));
}

mod mux {
    //! Suite 2: PTY hosting, screens and lifecycle events.

    use h1::env::Vars;
    use h1::mux::{Mux, MuxMsg, SpawnSpec, Tag};
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn mux() -> (Mux, Receiver<MuxMsg>) {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let mux = Mux::new(Arc::new(move |m| {
            let _ = tx.lock().unwrap().send(m);
        }));
        (mux, rx)
    }

    fn shell(name: &str, script: &str) -> SpawnSpec {
        SpawnSpec {
            name: name.into(),
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            cwd: "/".into(),
            env: Vars::from([("GREETING".into(), "hello".into())]),
            cols: 40,
            rows: 10,
            tag: Tag::default(),
        }
    }

    fn until(mux: &mut Mux, rx: &Receiver<MuxMsg>, done: impl Fn(&mut Mux) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(mux) {
            assert!(
                Instant::now() < end,
                "timed out; events: {:?}",
                mux.bus.since(0).events
            );
            if let Ok(m) = rx.recv_timeout(Duration::from_millis(50)) {
                mux.handle(m);
                // A flood arrives in thousands of pieces; take what is waiting.
                for m in rx.try_iter().take(512) {
                    mux.handle(m);
                }
            }
            mux.tick();
        }
    }

    fn child_pid(mux: &mut Mux, name: &str) -> u32 {
        let text = mux.named(name).unwrap().text();
        let at = text
            .find("CHILD=")
            .unwrap_or_else(|| panic!("no CHILD in {text:?}"));
        text[at + 6..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .unwrap()
    }

    fn process_gone(pid: u32) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let state = stat.rsplit(") ").next().unwrap_or("").chars().next();
            if stat.is_empty() || state == Some('Z') {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn assert_tree_ends(pid: u32, what: &str) {
        let gone = process_gone(pid);
        if !gone {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status();
        }
        assert!(gone, "{what}: child {pid} still running");
    }

    #[test]
    fn killing_a_pane_ends_a_setsid_child_that_ignores_term() {
        let (mut mux, rx) = mux();
        let script =
            "setsid sh -c 'trap \'\' TERM HUP; exec sleep 60' & echo CHILD=$!; echo up; sleep 60";
        let id = mux.spawn(shell("stubborn-child", script)).unwrap();
        until(&mut mux, &rx, |m| {
            m.named("stubborn-child").unwrap().text().contains("up")
        });
        let pid = child_pid(&mut mux, "stubborn-child");
        mux.kill(id, "KIA: test");
        until(&mut mux, &rx, |m| {
            !m.named("stubborn-child").unwrap().alive()
        });
        assert_tree_ends(pid, "pane killed");
    }
}
