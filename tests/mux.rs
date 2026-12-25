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
