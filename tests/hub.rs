//! The hub: one window over every live scope, looking only.

use h1::hub::{collect, page, scope_entry, token_ok};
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
    ]});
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
}

/// A daemon that answers ping and state, and checks it was asked with its
/// own token. Returns its port.
fn fake_daemon() -> u16 {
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
                json!({"scope": "/tmp/scope-a", "stopping": false})
            } else {
                assert!(request.contains("/v1/state"), "unexpected: {request}");
                json!({"panes": [{"id": 1, "name": "unit-1", "cols": 80,
                    "rows": 24, "exit": null, "note": "", "command": "pi",
                    "screen": [[{"t": "alive and well"}]]}]})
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
        json!({"port": fake_daemon(), "token": "daemon-secret", "pid": 1,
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
    let shown = out.to_string();
    assert!(!shown.contains("daemon-secret"), "daemon token leaked");
    assert!(!shown.contains("dead-secret"), "daemon token leaked");
}

#[test]
fn collect_with_no_scopes_is_empty() {
    let home = std::env::temp_dir().join(format!("h1-hub-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    assert_eq!(collect(&home), json!({"scopes": []}));
}

#[test]
fn page_asks_the_hub_with_its_token() {
    let page = page();
    assert!(page.contains("/v1/all"));
    assert!(page.contains("x-h1-token"));
    assert!(!page.contains("daemon-secret"));
}
