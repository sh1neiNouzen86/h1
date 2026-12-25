//! The hub: one window over every live scope, looking only.

use h1::hub::{collect, live_hub, page, record_hub, scope_entry, token_ok};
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

#[test]
fn scope_entry_maps_terminals() {
    let state = json!({"panes": [
        {"id": 1, "name": "unit-1", "cols": 80, "rows": 24, "exit": null,
         "note": "working", "command": "pi",
         "screen": [[{"t": "hello "}, {"t": "world"}], [{"t": "next"}]]},
        {"id": 2, "name": "unit-2", "cols": 40, "rows": 10, "exit": 3,
         "note": "", "command": "sh", "screen": []}
    ], "run": {"units": [
        {"name": "unit-1", "state": "running", "note": "building"},
        {"name": "unit-2", "state": "running", "note": "waiting on the owner: permission prompt"},
        {"name": "unit-3", "state": "done", "note": "done"},
        {"name": "unit-4", "state": "queued", "note": ""}
    ]}});
    let entry = scope_entry("/tmp/scope-a", &state);
    assert_eq!(entry["path"], "/tmp/scope-a");
    let terms = entry["terminals"].as_array().unwrap();
    assert_eq!(terms.len(), 2);
    assert_eq!(terms[0]["name"], "unit-1");
    assert_eq!(terms[0]["alive"], true);
    assert_eq!(terms[0]["cols"], 80);
    assert_eq!(terms[0]["rows"], 24);
    assert_eq!(terms[0]["text"], "hello world\nnext");
    assert_eq!(terms[1]["alive"], false);
    assert_eq!(terms[1]["exit"], 3);
    assert_eq!(
        entry["counts"],
        json!({"working": 1, "waiting_owner": 1, "done": 1})
    );
}

/// A daemon that answers ping and state, and checks it was asked with its
/// own token. Returns its port.
fn fake_daemon(scope: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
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
            let body = if request.contains("/v1/ping") {
                json!({"scope": scope, "stopping": false})
            } else {
                assert!(request.contains("/v1/state"), "unexpected: {request}");
                json!({"panes": [{"id": 1, "name": "unit-1", "cols": 80,
                "rows": 24, "exit": null, "note": "", "command": "pi",
                "screen": [[{"t": "alive and well"}]]}],
                "run": {"units": [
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
fn collect_lists_live_scopes_and_skips_dead_ones() {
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
    let _ = std::fs::remove_dir_all(&home);
    let scopes = out["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 1, "dead scope skipped: {out}");
    assert_eq!(scopes[0]["path"], "/tmp/scope-a");
    assert_eq!(scopes[0]["terminals"][0]["name"], "unit-1");
    assert_eq!(scopes[0]["terminals"][0]["text"], "alive and well");
    assert_eq!(
        out["counts"],
        json!({"working": 1, "waiting_owner": 1, "done": 1})
    );
    let shown = out.to_string();
    assert!(!shown.contains("daemon-secret"), "daemon token leaked");
    assert!(!shown.contains("dead-secret"), "daemon token leaked");
}

#[test]
fn collect_with_no_scopes_is_empty() {
    let home = std::env::temp_dir().join(format!("h1-hub-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    assert_eq!(
        collect(&home),
        json!({"scopes": [], "counts": {"working": 0, "waiting_owner": 0, "done": 0}})
    );
}

#[test]
fn page_asks_the_hub_with_its_token() {
    let page = page();
    assert!(page.contains("/v1/all"));
    assert!(page.contains("x-h1-token"));
    assert!(!page.contains("daemon-secret"));
    assert!(page.contains("waiting on the owner"));
    assert!(page.contains("100dvh"));
    assert!(
        !page.contains("innerHTML"),
        "agent text only via textContent"
    );
}

#[test]
fn collect_puts_newest_scope_first() {
    let home = std::env::temp_dir().join(format!("h1-hub-newest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    for (dir, scope) in [("scope-a-1", "/tmp/scope-a"), ("scope-b-2", "/tmp/scope-b")] {
        let at = home.join("scopes").join(dir);
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(
            at.join("daemon.json"),
            json!({"port": fake_daemon(scope), "token": "daemon-secret", "pid": 1, "scope": scope})
                .to_string(),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    let out = collect(&home);
    let _ = std::fs::remove_dir_all(&home);
    let paths: Vec<&str> = out["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["path"].as_str())
        .collect();
    assert_eq!(
        paths,
        ["/tmp/scope-b", "/tmp/scope-a"],
        "newest first: {out}"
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

#[test]
fn a_card_says_its_unit_is_waiting_on_the_owner() {
    let state = json!({"panes": [
        {"id": 1, "name": "u-1", "exit": null, "note": "", "screen": []},
        {"id": 2, "name": "u-1", "exit": 1, "note": "killed: by hand", "screen": []}
    ], "run": {"units": [
        {"name": "u-1", "state": "running", "note": "waiting on the owner: permission prompt"}
    ]}});
    let entry = scope_entry("/tmp/scope-a", &state);
    let note = "waiting on the owner: permission prompt";
    assert_eq!(entry["terminals"][0]["note"], note);
    // An ended terminal of the same name keeps its own ending.
    assert_eq!(entry["terminals"][1]["note"], "killed: by hand");
}

#[test]
fn a_hung_daemon_does_not_stall_the_page() {
    let home = std::env::temp_dir().join(format!("h1-hub-hung-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    // Accepts (the backlog does) and never answers.
    let hung = TcpListener::bind("127.0.0.1:0").unwrap();
    for (dir, port) in [
        ("scope-a-1", fake_daemon("/tmp/scope-a")),
        ("scope-h-2", hung.local_addr().unwrap().port()),
    ] {
        let at = home.join("scopes").join(dir);
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(
            at.join("daemon.json"),
            json!({"port": port, "token": "daemon-secret", "pid": 1, "scope": "/tmp/x"})
                .to_string(),
        )
        .unwrap();
    }
    let began = std::time::Instant::now();
    let out = collect(&home);
    let took = began.elapsed();
    let _ = std::fs::remove_dir_all(&home);
    assert!(took.as_secs() < 5, "took {took:?}");
    assert_eq!(out["scopes"].as_array().unwrap().len(), 1, "{out}");
}

#[test]
fn a_slow_or_long_answer_still_proves_the_hub_alive() {
    let home = std::env::temp_dir().join(format!("h1-hub-long-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    for (wait_ms, pad) in [(0, 1), (1200, 0)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(wait_ms));
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
            // Byte 4096 of the reply falls inside a three-byte character.
            let fill = "x".repeat((4096 - head.len() - 1) % 3 * pad);
            let body = format!("{fill}{}", "\u{2500}".repeat(3000 * pad));
            let _ = write!(stream, "{head}{body}");
        });
        record_hub(&home, port, "hub-secret").unwrap();
        assert!(live_hub(&home).is_some(), "wait {wait_ms} ms, pad {pad}");
    }
    let _ = std::fs::remove_dir_all(&home);
}
