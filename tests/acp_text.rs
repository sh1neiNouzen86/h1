//! An ACP unit that is only streaming text is still being heard from.
//! Alone in its file: it shortens the hang limit for the whole process.

#![cfg(unix)]

use h1::agents::Agents;
use h1::env::Vars;
use h1::mux::Mux;
use h1::plan::{Input, build};
use h1::run::Run;
use h1::units::State;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One finished tool call, then text and nothing else.
const AGENT: &str = r#"
import json, sys, time
def send(v):
    print(json.dumps(dict(v, jsonrpc="2.0")), flush=True)
def update(u):
    send({"method": "session/update", "params": {"sessionId": "s", "update": u}})
for line in sys.stdin:
    m = json.loads(line)
    if m.get("method") == "initialize":
        send({"id": m["id"], "result": {"protocolVersion": 1}})
    elif m.get("method") == "session/new":
        send({"id": m["id"], "result": {"sessionId": "s"}})
    elif m.get("method") == "session/prompt":
        for status in ("in_progress", "completed"):
            update({"sessionUpdate": "tool_call", "toolCallId": "1", "status": status})
        while True:
            update({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "still writing "}})
            time.sleep(0.1)
"#;

#[test]
fn streaming_text_is_not_silence() {
    // SAFETY: the only test in this binary; no other thread reads it yet.
    unsafe { std::env::set_var("H1_HANG_S", "1") };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("acp-text");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.py"), AGENT).unwrap();
    let bp = format!(
        r#"defaults {{ spawn_every = "50ms" }}
        house "a" {{ acp = ["python3", "{}"] }}
        production "u" {{ houses = ["a"] units = 1 brief = "job" stall = "1s" }}"#,
        dir.join("agent.py").display()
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
    let (mux_tx, mux_in) = channel();
    let mux_tx = Arc::new(Mutex::new(mux_tx));
    let mut mux = Mux::new(Arc::new(move |m| {
        let _ = mux_tx.lock().unwrap().send(m);
    }));
    let mut run = Run::new(plan, dir.join("units"), Arc::new(|_| {}));
    let (acp_tx, acp_in) = channel();
    run.units.agents = Some(Agents::new(acp_tx));
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        while let Ok(m) = mux_in.try_recv() {
            mux.handle(m);
        }
        while let Ok((owner, out)) = acp_in.recv_timeout(Duration::from_millis(30)) {
            run.units.acp(&mut mux, &owner, out);
            if Instant::now() >= end {
                break;
            }
        }
        run.tick(&mut mux);
        mux.tick();
    }
    let unit = &run.units.list[0];
    let seen = (unit.state, unit.attempt, unit.doing.clone());
    mux.kill_all();
    assert_eq!(seen, (State::Running, 1, "working".to_string()));
}
