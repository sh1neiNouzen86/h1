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
    let page = mux.bus.since(0);
    let kinds: Vec<&str> = page.events.iter().map(|e| e.kind.as_str()).collect();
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
    let page = mux.bus.since(0);
    let last = page.events.last().unwrap();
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

/// The real binary, started where only a few files may be open.
#[test]
fn a_low_file_limit_does_not_cap_the_terminals() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mux-files");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A soft limit of 64 is spent by about twenty terminals.
    let script = r#"ulimit -Sn 64
        i=0; while [ $i -lt 40 ]; do "$H1" run p$i -- sleep 30 || exit 1; i=$((i+1)); done
        "$H1" ls; "$H1" down"#;
    let out = std::process::Command::new("sh")
        .args(["-c", script])
        .current_dir(&dir)
        .env("H1", env!("CARGO_BIN_EXE_h1"))
        .env("H1_HOME", dir.join("home"))
        .env("H1_SCOPE", &dir)
        // Not a unit: inherited unit credentials would send these
        // commands to the real daemon, which refuses them.
        .env_remove("H1_UNIT")
        .env_remove("H1_UNIT_TOKEN")
        .env_remove("H1_UNIT_URL")
        .env_remove("H1_UNIT_DIR")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("p39"), "{said}");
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
fn a_leader_that_exits_leaves_no_orphan() {
    let (mut mux, rx) = mux();
    mux.spawn(shell("gone", "sleep 60 & echo CHILD=$!; exit 0"))
        .unwrap();
    until(&mut mux, &rx, |m| {
        !m.named("gone").unwrap().alive() && m.named("gone").unwrap().text().contains("CHILD=")
    });
    let pid = child_pid(&mut mux, "gone");
    assert_tree_ends(pid, "leader exited");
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
