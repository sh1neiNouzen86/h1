//! Suite 5: what happens to a unit: KIA, next house, health, stall, done.

use h1::engine::{Call, Houses, Limits, Seen, Slot, Verdict, decide};
use h1::env::Vars;
use h1::health;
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

#[test]
fn verdicts() {
    let limits = Limits {
        stall: secs(60),
        budget: Some(1000),
        spin: 8,
        drift: 0,
        ..Limits::default()
    };
    let working = Seen {
        age: secs(100),
        quiet: secs(1),
        tokens: Some(10),
        ..Seen::default()
    };
    let got = |change: &dyn Fn(&mut Seen)| {
        let mut seen = working.clone();
        change(&mut seen);
        decide(&seen, &limits)
    };
    let kia = |v: Verdict, has: &str| {
        assert!(matches!(&v, Verdict::Kia(w) if w.contains(has)), "{v:?}");
    };
    assert_eq!(got(&|_| {}), Verdict::Keep);
    assert_eq!(got(&|s| (s.done, s.exit) = (true, Some(0))), Verdict::Done);
    kia(got(&|s| s.exit = Some(0)), "before it was done");
    kia(
        got(&|s| (s.exit, s.killed) = (Some(9), Some("by hand"))),
        "by hand",
    );
    kia(got(&|s| s.quiet = secs(60)), "stalled");
    kia(got(&|s| s.tokens = Some(1000)), "out of health");
    let early = got(&|s| (s.exit, s.age) = (Some(1), secs(3)));
    assert!(matches!(early, Verdict::HouseDown(_)));
    let limited = got(&|s| (s.trouble, s.quiet) = (Some("rate limit"), secs(20)));
    assert!(matches!(limited, Verdict::HouseDown(_)));

    // Half health: compact, once.
    assert_eq!(got(&|s| s.tokens = Some(500)), Verdict::Compact);
    assert_eq!(
        got(&|s| (s.tokens, s.compacted) = (Some(500), true)),
        Verdict::Keep
    );

    // pi reports usage, or h1 counts the text.
    let silent =
        r#"{"type":"message","message":{"content":"0123456789012345678901","usage":{"input":0}}}"#;
    assert_eq!(health::count(silent), 6);
    let told = r#"{"type":"message","message":{"content":"x","usage":{"input":7,"output":3,"cacheRead":90}}}"#;
    assert_eq!(health::count(told), 100);
}

#[test]
fn spinning_units_are_replaced() {
    let call = |hash, tool| Call { hash, tool };
    let seen = |calls| Seen {
        age: secs(100),
        quiet: secs(1),
        calls,
        ..Seen::default()
    };
    let limits = |spin| Limits {
        stall: secs(60),
        budget: None,
        spin,
        drift: 0,
        ..Limits::default()
    };
    let same = vec![call("a", "bash"); 8];
    assert_eq!(
        decide(&seen(&same), &limits(8)),
        Verdict::Kia("spinning: bash gave the same result 8 times".into())
    );
    let ab: Vec<_> = (0..16)
        .map(|i| {
            if i % 2 == 0 {
                call("a", "read")
            } else {
                call("b", "bash")
            }
        })
        .collect();
    assert!(matches!(decide(&seen(&ab), &limits(8)), Verdict::Kia(_)));
    let changing: Vec<_> = ["a", "b", "c", "d", "e", "f", "g", "h"]
        .into_iter()
        .map(|h| call(h, "bash"))
        .collect();
    assert_eq!(decide(&seen(&changing), &limits(8)), Verdict::Keep);
    assert_eq!(decide(&seen(&same), &limits(0)), Verdict::Keep);
    // Old repeats fall out of the last 2*spin window.
    let mut old = vec![call("a", "bash"); 8];
    old.extend(changing.iter().copied());
    old.extend(changing.iter().copied());
    assert_eq!(decide(&seen(&old), &limits(8)), Verdict::Keep);

    // Drift is opt-in: N calls in a row with no edit or write.
    let drift = Limits {
        drift: 4,
        ..limits(0)
    };
    let reads = vec![
        call("a", "read"),
        call("b", "bash"),
        call("c", "read"),
        call("d", "bash"),
    ];
    assert_eq!(
        decide(&seen(&reads), &drift),
        Verdict::Kia("drifting: 4 tool calls with no edit or write".into())
    );
    let wrote = vec![
        call("a", "read"),
        call("b", "edit"),
        call("c", "read"),
        call("d", "bash"),
    ];
    assert_eq!(decide(&seen(&wrote), &drift), Verdict::Keep);
    assert_eq!(decide(&seen(&reads), &limits(0)), Verdict::Keep);
}

#[test]
fn ladder_takes_the_next_house_with_room() {
    let slot = |name: &str, slots| Slot {
        name: name.into(),
        slots,
        busy: 0,
        down_until: None,
        failures: 0,
        ready: true,
    };
    let mut houses = Houses(vec![slot("a", 1), slot("b", 1)]);
    let ladder = ["a".to_string(), "b".to_string()];
    let now = Instant::now();
    assert_eq!(houses.take(&ladder, now).as_deref(), Some("a"));
    assert_eq!(houses.take(&ladder, now).as_deref(), Some("b"));
    assert_eq!(houses.take(&ladder, now), None, "full: the unit waits");
    houses.release("a");
    houses.rest("a", now + secs(30));
    assert_eq!(houses.take(&ladder, now), None);
    assert_eq!(houses.take(&ladder, now + secs(31)).as_deref(), Some("a"));
}

enum Msg {
    Mux(MuxMsg),
    Probe(Probed),
}

/// Spawn one, then ask for more: raising the queue cap on the live
/// run admits queued units; lowering it kills nothing.
#[test]
fn queue_cap_raises_on_the_live_run() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("queue");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bp = r#"
        house "h" { run = ["sh", "-c", "sleep 60"] slots = 3 }
        production "gate" { run = ["sh", "-c", "sleep 60"] health = "log:up" }
        production "u" {
          houses = ["h"]
          units = 3
          queue = 1
          brief = "job"
          done = "file:out"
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
    let mut run = Run::new(plan, dir.join("units"), Arc::new(|_| {}));
    let states = |run: &Run| run.units.list.iter().map(|u| u.state).collect::<Vec<_>>();
    assert_eq!(states(&run), [State::Waiting, State::Queued, State::Queued]);
    assert!(run.set_queue("ghost", 2).is_err());
    assert!(run.set_queue("gate", 2).is_err(), "a service has no queue");
    assert!(run.set_queue("u", 0).is_err());
    assert_eq!(run.set_queue("u", 2).unwrap(), "u: queue 1 -> 2");
    let mut mux = Mux::new(Arc::new(|_| {}));
    run.tick(&mut mux);
    assert_eq!(
        states(&run),
        [State::Waiting, State::Waiting, State::Queued]
    );
    // Lowering stops admission; it does not send a unit back.
    run.set_queue("u", 1).unwrap();
    run.tick(&mut mux);
    assert_eq!(
        states(&run),
        [State::Waiting, State::Waiting, State::Queued]
    );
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

/// A waiting unit's note names why it waits: dependency, disk, cooling.
#[test]
fn waiting_note_names_the_reason() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-why-waiting");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bp = r#"
        defaults { spawn_every = "1ms" }
        house "good" { run = ["sh", "-c", "sleep 60"] slots = 3 }
        production "a" { houses = ["good"] units = 1 brief = "a" }
        production "b" { houses = ["good"] units = 1 brief = "b" after = ["a"] }"#;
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
    let (tx, _inbox) = channel();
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
    run.tick(&mut mux);
    mux.tick();
    assert_eq!(run.units.list[1].note, "waiting: a not done");
    run.units.list[0].state = State::Done;
    run.units.min_free_mb = 1 << 40;
    std::thread::sleep(Duration::from_millis(5));
    run.tick(&mut mux);
    mux.tick();
    assert_eq!(run.units.list[1].note, "waiting: low disk");
    run.units.min_free_mb = 0;
    run.units.houses.rest("good", Instant::now() + secs(60));
    std::thread::sleep(Duration::from_millis(5));
    run.tick(&mut mux);
    mux.tick();
    assert!(
        run.units.list[1]
            .note
            .starts_with("waiting: house good cooling"),
        "{:?}",
        run.units.list[1].note
    );
    mux.kill_all();
}

/// A stalled unit whose terminal ignores SIGTERM/SIGHUP: the replacement
/// waits for the old pane to actually die instead of being refused as a
/// duplicate name (which counted a try and a house death, forever).
#[test]
fn replacement_waits_for_a_stubborn_terminal_to_die() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-stubborn");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent = "trap '' TERM HUP\nif [ ! -e tried ]; then touch tried; echo thinking; sleep 60; fi\necho ok > out; echo wrote; sleep 60\n";
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "stubborn" { run = ["sh", "agent.sh"] }
        production "u" {
          houses = ["stubborn"]
          units = 1
          brief = "write out"
          done = "file:out"
          stall = "3s"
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
    let end = Instant::now() + secs(30);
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
    }
    let log: Vec<String> = mux
        .bus
        .since(0)
        .events
        .iter()
        .map(|e| format!("{} {} {}", e.kind, e.pane, e.detail))
        .collect();
    assert_eq!(run.units.list[0].state, State::Done, "{log:#?}");
    assert_eq!(run.units.list[0].attempt, 2, "{log:#?}");
    assert!(
        !log.iter().any(|l| l.contains("already running")),
        "{log:#?}"
    );
    assert_eq!(
        log.iter().filter(|l| l.starts_with("kia u-1")).count(),
        1,
        "{log:#?}"
    );
    assert_eq!(
        log.iter().filter(|l| l.starts_with("spawned u-1")).count(),
        2,
        "{log:#?}"
    );
    mux.kill_all();
}

#[cfg(feature = "usage")]
#[test]
fn usage_records_keep_the_unknown_and_drop_the_expired() {
    use h1::tracker::{parse_agy, parse_report, seconds};
    let report = serde_json::json!({
        "service": "demo", "measure": "requests", "used": 30, "limit": 120,
        "resets_at": "2026-12-23T11:49:49Z"
    });
    let reset = 1_798_026_589;
    assert_eq!(seconds("2026-12-23T18:49:49.5+07:00"), Some(reset));
    let record = parse_report(report, reset - 60).unwrap();
    assert_eq!(record.resets_at, Some(reset));
    assert_eq!(
        (record.source.as_str(), record.seen_at),
        ("report", reset - 60)
    );
    assert_eq!(record.clone().at(reset - 1).ratio(), Some(0.25));
    let after = record.at(reset);
    assert_eq!(
        (after.used, after.limit, after.ratio()),
        (None, Some(120), None)
    );
    let typo = serde_json::json!({ "service": "demo", "measure": "m", "usd": 3 });
    assert!(parse_report(typo, reset).is_err());

    let said = "Gemini Models\tWeekly Limit Remaining\t0%\t2026-12-23T11:49:49Z\n\
                Gemini Models\tFive Hour Limit Remaining\tdisabled\t\nnoise\n";
    let read = parse_agy(said, reset);
    assert_eq!(read.len(), 1);
    assert_eq!(
        (read[0].measure.as_str(), read[0].used),
        ("Weekly Limit", Some(100))
    );
}

#[test]
fn notes_stay_with_the_job_and_instructions_stay_in_the_project() {
    let dir = std::env::temp_dir().join(format!("h1-context-{}", std::process::id()));
    let project = dir.join("project");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(project.join("sub")).unwrap();
    std::fs::write(dir.join("outside"), "not yours").unwrap();
    std::fs::write(project.join("AGENTS.md"), "root rule").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("outside"), project.join("sub/AGENTS.md")).unwrap();
    let text = h1::context::instructions(&dir.join("home"), &project.join("sub"));
    assert!(text.contains("root rule") && !text.contains("not yours"));

    let notes = h1::context::Notes::of(&dir, "api-1", "report.md");
    for step in 0..40 {
        notes
            .add(&format!("step {step}\n{}", "x".repeat(300)))
            .unwrap();
    }
    let kept = notes.read();
    assert!(kept.len() <= 4000 && kept.contains("step 39") && !kept.contains("step 0 "));
    assert!(kept.lines().all(|line| line.starts_with("- step ")));
    assert!(
        h1::context::Notes::of(&dir, "api-1", "other.md")
            .read()
            .is_empty()
    );
    notes.close();
    assert!(notes.read().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A decide line: one worker, then a decision unit answers yes, yes, no,
/// so three workers run and the plan finishes.
#[test]
fn decide_asks_until_the_answer_is_no() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-decide");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent = r#"
        case "$H1_UNIT" in
          *-ask-*)
            n=$(cat answers 2>/dev/null || echo 0); n=$((n + 1)); echo $n > answers
            if [ $n -lt 3 ]; then echo yes > units/$H1_UNIT.answer
            else echo no > units/$H1_UNIT.answer; fi ;;
          *) sleep 0.2; echo ok > out-$H1_UNIT ;;
        esac"#;
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "shell" { run = ["sh", "agent.sh"] slots = 5 }
        production "u" {
          houses = ["shell"]
          queue = 5
          brief = "write out-${unit}"
          done = "file:out-${unit}"
          decide = { house = "shell" question = "Spawn more?" }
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
    assert_eq!(run.units.list.len(), 1, "a decide line starts with one");
    let end = Instant::now() + secs(30);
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
    }
    let names: Vec<&str> = run.units.list.iter().map(|u| u.name.as_str()).collect();
    assert_eq!(
        names,
        ["u-1", "u-ask-1", "u-2", "u-ask-2", "u-3", "u-ask-3"],
        "yes, yes, no makes three workers"
    );
    assert!(run.units.list.iter().all(|u| u.state == State::Done));
    assert_eq!(
        std::fs::read_to_string(dir.join("answers")).unwrap().trim(),
        "3"
    );
    mux.kill_all();
}

/// An observer: one worker finishes, then the observer unit answers
/// yes and the milestone is met.
#[test]
fn observer_asks_once_when_lines_finish() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-observer");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent = r#"
        case "$H1_UNIT" in
          *-ask-*) echo yes > units/$H1_UNIT.answer ;;
          *) sleep 0.2; echo ok > out-$H1_UNIT ;;
        esac"#;
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "shell" { run = ["sh", "agent.sh"] slots = 5 }
        observer { house = "shell" question = "Met?" }
        production "u" {
          houses = ["shell"]
          units = 1
          brief = "write out-${unit}"
          done = "file:out-${unit}"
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
    let end = Instant::now() + secs(30);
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
    }
    assert!(run.units.finished());
    let observer = run
        .units
        .list
        .iter()
        .find(|u| u.name == "observer-ask-1")
        .expect("observer unit");
    assert_eq!(observer.state, State::Done);
    assert_eq!(run.units.met, Some(true));
    assert_eq!(run.status()["milestone"]["met"], true);
    mux.kill_all();
}

/// An observer that says no runs every line again for a second round;
/// a yes then meets the milestone.
#[test]
fn observer_runs_a_second_round() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-observer-rounds");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent = r#"
        case "$H1_UNIT" in
          observer-ask-1) echo no > units/$H1_UNIT.answer ;;
          observer-ask-2) echo yes > units/$H1_UNIT.answer ;;
          *) n=$(cat rounds 2>/dev/null || echo 0); n=$((n + 1)); echo $n > rounds
             sleep 0.2; echo ok > out-$n-$H1_UNIT ;;
        esac"#;
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "shell" { run = ["sh", "agent.sh"] slots = 5 }
        observer { house = "shell" question = "Met?" rounds = 2 }
        production "u" {
          houses = ["shell"]
          units = 1
          brief = "write out-${round}-${unit}"
          done = "file:out-${round}-${unit}"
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
    let end = Instant::now() + secs(30);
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
    }
    assert!(run.units.finished());
    assert_eq!(run.units.round, 2);
    assert_eq!(run.units.met, Some(true));
    assert_eq!(run.status()["milestone"]["round"], 2);
    assert!(dir.join("out-1-u-1").exists());
    assert!(dir.join("out-2-u-1").exists());
    mux.kill_all();
}

/// An observer validate objection reruns the first line before its
/// dependents start; a clear no then lets them run.
#[test]
fn observer_validates_before_dependents() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-observer-validate");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent = r#"
        case "$H1_UNIT" in
          observer-validate-1-1) echo missing tests > units/$H1_UNIT.answer ;;
          observer-validate-1-2) echo no > units/$H1_UNIT.answer ;;
          observer-ask-1) echo yes > units/$H1_UNIT.answer ;;
          a-1) echo run >> a-runs; echo ok > out-$H1_UNIT ;;
          *) echo ok > out-$H1_UNIT ;;
        esac"#;
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "shell" { run = ["sh", "agent.sh"] slots = 5 }
        observer { house = "shell" question = "Met?" rounds = 1 validate = "Would it fail?" }
        production "a" {
          houses = ["shell"]
          units = 1
          brief = "write out-${unit}"
          done = "file:out-${unit}"
        }
        production "b" {
          houses = ["shell"]
          units = 1
          after = ["a"]
          brief = "write out-${unit}"
          done = "file:out-${unit}"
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
    let end = Instant::now() + secs(30);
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
    }
    assert!(run.units.finished());
    assert_eq!(run.units.met, Some(true));
    let b = run
        .units
        .list
        .iter()
        .find(|u| u.name == "b-1")
        .expect("b unit");
    assert_eq!(b.state, State::Done);
    for name in ["observer-validate-1-1", "observer-validate-1-2"] {
        let v = run
            .units
            .list
            .iter()
            .find(|u| u.name == name)
            .expect("validate unit");
        assert_eq!(v.state, State::Done);
    }
    let a_runs = std::fs::read_to_string(dir.join("a-runs")).unwrap();
    assert_eq!(a_runs.lines().count(), 2);
    mux.kill_all();
}

/// A failed worker does not stall asking: yes adds u-2, u-2 fails,
/// the next ask says yes again, and a third ask ends the plan with no.
#[test]
fn decide_asks_again_after_a_worker_fails() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-decide-failed");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent = r#"
        case "$H1_UNIT" in
          *-ask-*)
            n=$(cat answers 2>/dev/null || echo 0); n=$((n + 1)); echo $n > answers
            if [ $n -lt 3 ]; then echo yes > units/$H1_UNIT.answer
            else echo no > units/$H1_UNIT.answer; fi ;;
          u-2) exit 0 ;;
          *) sleep 0.2; echo ok > out-$H1_UNIT ;;
        esac"#;
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "shell" { run = ["sh", "agent.sh"] slots = 5 }
        production "u" {
          houses = ["shell"]
          queue = 5
          respawn = 0
          brief = "write out-${unit}"
          done = "file:out-${unit}"
          decide = { house = "shell" question = "Spawn more?" }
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
    let end = Instant::now() + secs(15);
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
    }
    let names: Vec<&str> = run.units.list.iter().map(|u| u.name.as_str()).collect();
    assert_eq!(
        names,
        ["u-1", "u-ask-1", "u-2", "u-ask-2", "u-3", "u-ask-3"],
        "yes, a failed u-2, yes again, then no"
    );
    let failed: Vec<&str> = run
        .units
        .list
        .iter()
        .filter(|u| u.state == State::Failed)
        .map(|u| u.name.as_str())
        .collect();
    assert_eq!(failed, ["u-2"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("answers")).unwrap().trim(),
        "3"
    );
    mux.kill_all();
}

/// A unit that never starts working is replaced by the observer's
/// spawn watch, and the check is listed in the status.
#[test]
fn observer_replaces_a_silent_unit() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("engine-observer-spawn");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent = r#"
        case "$H1_UNIT" in
          *-ask-*) echo yes > units/$H1_UNIT.answer ;;
          *) if [ -e marker ]; then echo ok > out-$H1_UNIT;
             else touch marker; sleep 30; fi ;;
        esac"#;
    std::fs::write(dir.join("agent.sh"), agent).unwrap();
    let bp = r#"
        defaults { spawn_every = "50ms" }
        house "shell" { run = ["sh", "agent.sh"] slots = 5 }
        observer { house = "shell" question = "Met?" spawn = "1s" }
        production "u" {
          houses = ["shell"]
          units = 1
          brief = "write out-${unit}"
          done = "file:out-${unit}"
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
    let end = Instant::now() + secs(30);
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
    }
    assert!(run.units.finished());
    let unit = run
        .units
        .list
        .iter()
        .find(|u| u.name == "u-1")
        .expect("worker unit");
    assert_eq!(unit.state, State::Done);
    assert!(unit.attempt >= 2, "attempt {}", unit.attempt);
    let checks = run.status()["observer"].clone();
    assert!(
        checks
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["what"] == "replaced"),
        "{checks}"
    );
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

#[test]
fn long_tools_live_and_nothing_waits_for_ever() {
    let limits = Limits {
        stall: Duration::from_secs(60),
        ..Limits::default()
    };
    let secs = Duration::from_secs;
    let building = Seen {
        tool_running: true,
        quiet: secs(1800),
        silent: Some(secs(1800)),
        ..Seen::default()
    };
    assert_eq!(decide(&building, &limits), Verdict::Keep);
    let stale_trouble = Seen {
        trouble: Some("rate limit"),
        ..building.clone()
    };
    assert_eq!(decide(&stale_trouble, &limits), Verdict::Keep);
    let endless = Seen {
        silent: Some(secs(2700)),
        ..building.clone()
    };
    assert!(matches!(decide(&endless, &limits), Verdict::Kia(_)));
    let held = Seen {
        prompt: Some("do you trust"),
        quiet: secs(300),
        ..Seen::default()
    };
    assert!(matches!(decide(&held, &limits), Verdict::HouseDown(_)));
    let spinning_screen = Seen {
        age: secs(3 * 3600),
        ..Seen::default()
    };
    assert!(matches!(decide(&spinning_screen, &limits), Verdict::Kia(_)));
}

#[test]
fn why_waiting_names_the_blocking_house() {
    let now = Instant::now();
    let slot = |name: &str, busy, down_until, ready| Slot {
        name: name.into(),
        slots: 1,
        busy,
        down_until,
        failures: 0,
        ready,
    };
    let ladder = vec!["a".to_string(), "b".to_string()];
    let cooling = Houses(vec![
        slot("a", 1, Some(now + secs(90)), true),
        slot("b", 1, None, true),
    ]);
    assert_eq!(
        cooling.why_waiting(&ladder, now),
        "waiting: house a cooling 90s"
    );
    let full = Houses(vec![slot("a", 1, None, true), slot("b", 0, None, false)]);
    assert_eq!(full.why_waiting(&ladder, now), "waiting: house a full");
    assert_eq!(
        full.why_waiting(&ladder[1..], now),
        "waiting: house b not ready"
    );
}
