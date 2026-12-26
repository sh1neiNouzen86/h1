//! The hub: one window over every live scope, looking only.

use h1::hub::{collect, live_hub, look, page, record_hub, token_ok};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;

#[test]
fn token_gate() {
    assert!(token_ok(Some("fresh"), "fresh"));
    assert!(!token_ok(Some("wrong"), "fresh"));
    assert!(!token_ok(None, "fresh"));
    assert!(!token_ok(Some(""), ""));
}

/// A daemon that answers ping and state, and checks it was asked with its
/// own token. Returns its port.
fn fake_daemon(scope: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "client closed early");
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length: usize = text[..end]
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if text.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let request = String::from_utf8_lossy(&data).into_owned();
            assert!(
                request.contains("x-h1-token: daemon-secret"),
                "hub must ask with the daemon token: {request}"
            );
            let body = if request.contains("/v1/feed") {
                json!({"entries": [{"who": "unit-1", "text": "built it"}]})
            } else if request.contains("/v1/ping") {
                json!({"scope": scope, "stopping": false})
            } else {
                assert!(request.contains("/v1/state"), "unexpected: {request}");
                json!({"panes": [{"id": 1, "name": "unit-1", "cols": 80,
                "rows": 24, "exit": null, "note": "", "command": "pi",
                "screen": [[{"t": "alive and well"}]]}],
                "run": {"file": "/tmp/scope-a/h1.bp", "units": [
                    {"name": "unit-1", "state": "running", "note": "building"},
                    {"name": "unit-2", "state": "running", "note": "waiting on the owner: permission prompt"},
                    {"name": "unit-3", "state": "done", "note": "done"}
                ]}})
            };
            let body = body.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    port
}

#[test]
fn the_hub_lists_live_scopes_and_only_reads_them() {
    let home = std::env::temp_dir().join(format!("h1-hub-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let live = home.join("scopes/scope-a-1");
    let dead = home.join("scopes/scope-b-2");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::create_dir_all(&dead).unwrap();
    // A port nothing listens on: bind, note it, let it go.
    let dead_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(
        live.join("daemon.json"),
        json!({"port": fake_daemon("/tmp/scope-a"), "token": "daemon-secret", "pid": 1,
               "scope": "/tmp/scope-a"})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dead.join("daemon.json"),
        json!({"port": dead_port, "token": "dead-secret", "pid": 2,
               "scope": "/tmp/scope-b"})
        .to_string(),
    )
    .unwrap();
    let out = collect(&home);
    let ask = |what: &str, run: &str| look(&home, what, &json!({ "run": run, "screens": true }));
    let state = ask("state", "/tmp/scope-a").unwrap();
    let feed = ask("feed", "/tmp/scope-a").unwrap();
    // Nothing that acts is passed on, and no answer comes for a dead run.
    for what in ["send", "key", "kill", "up", "down", "run", "resize", "done"] {
        assert!(ask(what, "/tmp/scope-a").is_err(), "{what} was passed on");
    }
    assert!(ask("state", "/tmp/scope-b").is_err());
    let _ = std::fs::remove_dir_all(&home);
    let scopes = out["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 1, "dead scope skipped: {out}");
    assert_eq!(scopes[0]["path"], "/tmp/scope-a");
    assert_eq!(scopes[0]["file"], "/tmp/scope-a/h1.bp");
    assert_eq!(state["panes"][0]["screen"][0][0]["t"], "alive and well");
    assert_eq!(state["daemon"], 1);
    assert_eq!(feed["entries"][0]["text"], "built it");
    assert_eq!(
        out["counts"],
        json!({"working": 1, "waiting_owner": 1, "done": 1})
    );
    let shown = format!("{out}{state}{feed}");
    assert!(!shown.contains("daemon-secret"), "daemon token leaked");
    assert!(!shown.contains("dead-secret"), "daemon token leaked");
}

#[test]
fn the_hub_serves_the_canvas_marked_to_only_look() {
    let page = page();
    assert!(page.contains("<body class=\"all list\">"));
    assert!(page.contains("x-h1-token"));
    assert!(page.contains("if (ALL) $(\"say\").remove();"));
    assert!(page.contains("waiting on the owner"));
    assert!(
        !page.contains("innerHTML"),
        "agent text only via textContent"
    );
}

#[test]
fn recorded_hub_is_reused_only_while_live() {
    let home = std::env::temp_dir().join(format!("h1-hub-record-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let dead_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    record_hub(&home, dead_port, "hub-secret").unwrap();
    assert_eq!(live_hub(&home), None, "dead hub is not reused");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        assert!(request.contains("POST /v1/all"), "{request}");
        assert!(request.contains("x-h1-token: hub-secret"), "{request}");
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .unwrap();
    });
    record_hub(&home, port, "hub-secret").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.join("hub.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "hub record holds its token");
    }
    assert_eq!(
        live_hub(&home),
        Some(format!("http://127.0.0.1:{port}/#t=hub-secret"))
    );
    let _ = std::fs::remove_dir_all(&home);
}
