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
        assert!(Instant::now() < end, "timed out; events: {:?}", mux.events);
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

#[test]
fn hosts_a_pty_and_keeps_its_screen() {
    let (mut mux, rx) = mux();
    let script = r#"printf '\033[31m%s\033[0m\n' "$GREETING"; read x; echo "got $x"; exit 3"#;
    mux.spawn(shell("a", script)).unwrap();
    assert!(
        mux.spawn(shell("a", "true"))
            .unwrap_err()
            .contains("already")
    );
    until(&mut mux, &rx, |m| {
        m.named("a").unwrap().text().contains("hello")
    });
    let first = mux.named("a").unwrap().styled().remove(0).remove(0);
    assert_eq!(first.t, "hello");
    assert!(first.f.is_some(), "colour was lost");

    mux.send("a", b"world\r").unwrap();
    until(&mut mux, &rx, |m| !m.named("a").unwrap().alive());
    let pane = mux.named("a").unwrap();
    assert_eq!(pane.exit, Some(3));
    assert!(pane.text().contains("got world"));
    let kinds: Vec<&str> = mux.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["spawned", "exited"]);
}

#[test]
fn a_spinner_is_not_progress() {
    let (mut mux, rx) = mux();
    let spin = r#"echo working; i=0; while :; do i=$((i+1)); printf '\r\342\240\213 %ss' $i; sleep 0.05; done"#;
    mux.spawn(shell("spin", spin)).unwrap();
    until(&mut mux, &rx, |m| {
        m.named("spin").unwrap().quiet() > Duration::from_millis(600)
    });
    assert!(mux.named("spin").unwrap().text().contains("working"));
}

#[test]
fn kill_is_forced_and_recorded() {
    let (mut mux, rx) = mux();
    let id = mux
        .spawn(shell("stubborn", "trap '' TERM HUP; echo up; sleep 60"))
        .unwrap();
    until(&mut mux, &rx, |m| {
        m.named("stubborn").unwrap().text().contains("up")
    });
    mux.kill(id, "KIA: test");
    until(&mut mux, &rx, |m| !m.named("stubborn").unwrap().alive());
    let last = mux.events.back().unwrap();
    assert_eq!(
        (last.kind.as_str(), last.detail.as_str()),
        ("exited", "KIA: test")
    );
}

#[test]
fn flooding_terminals_keep_their_exit_and_take_a_new_size() {
    let (mut mux, rx) = mux();
    for n in 0..20 {
        let flood = format!(
            "i=0; while [ $i -lt 2000 ]; do echo line-$i; i=$((i+1)); done; echo END; exit {}",
            n + 1
        );
        mux.spawn(shell(&format!("f{n}"), &flood)).unwrap();
    }
    mux.spawn(shell("size", "read x; stty size; sleep 30"))
        .unwrap();
    mux.resize("size", 100, 30).unwrap();
    mux.send("size", b"\r").unwrap();
    until(&mut mux, &rx, |m| {
        m.named("size").unwrap().text().contains("30 100")
    });
    until(&mut mux, &rx, |m| {
        (0..20).all(|n| !m.named(&format!("f{n}")).unwrap().alive())
    });
    for n in 0..20 {
        let pane = mux.named(&format!("f{n}")).unwrap();
        assert_eq!(pane.exit, Some(n + 1));
        assert!(pane.text().ends_with("END"), "{}", pane.text());
    }
    assert!(mux.resize("f0", 80, 24).is_err(), "it has exited");
    mux.kill_all();
}
