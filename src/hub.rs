//! One window over every live scope: `h1 canvas --all`.
//!
//! The hub only looks. It reads the daemon records under
//! `scope::home()/scopes/`, pings each daemon and asks for its state;
//! a dead scope is skipped and no daemon is started by looking.
//! Daemon tokens are used here, server-side, and never reach the page.

use crate::client::{Client, Info, info_file};
use crate::scope;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};
use tiny_http::{Header, Method, Response, Server};

const PAGE: &str = include_str!("hub.html");

/// How long one refresh of the page waits for the daemons.
const ANSWER_BY: Duration = Duration::from_secs(2);

pub fn page() -> &'static str {
    PAGE
}

pub fn token_ok(given: Option<&str>, token: &str) -> bool {
    !token.is_empty() && given == Some(token)
}

fn text_of(screen: &Value) -> String {
    let Some(rows) = screen.as_array() else {
        return String::new();
    };
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let line: String = row
                .as_array()
                .map(|runs| {
                    runs.iter()
                        .filter_map(|run| run["t"].as_str())
                        .collect::<String>()
                })
                .unwrap_or_default();
            line.trim_end().to_owned()
        })
        .collect();
    lines.join("\n").trim_end().to_owned()
}

fn counts_of(state: &Value) -> (u64, u64, u64) {
    let (mut working, mut waiting, mut done) = (0, 0, 0);
    let units = state["run"]["units"].as_array();
    if let Some(units) = units.filter(|u| !u.is_empty()) {
        for unit in units {
            let note = unit["note"].as_str().unwrap_or("");
            match unit["state"].as_str().unwrap_or("") {
                "done" => done += 1,
                "running" if note.starts_with("waiting on the owner") => waiting += 1,
                "running" => working += 1,
                _ if note.starts_with("waiting on the owner") => waiting += 1,
                _ => {}
            }
        }
        return (working, waiting, done);
    }
    for pane in state["panes"].as_array().into_iter().flatten() {
        let note = pane["note"].as_str().unwrap_or("");
        if !pane["exit"].is_null() {
            done += 1;
        } else if note.starts_with("waiting on the owner") {
            waiting += 1;
        } else {
            working += 1;
        }
    }
    (working, waiting, done)
}

/// One scope as the page sees it: its path and its terminals.
pub fn scope_entry(path: &str, state: &Value) -> Value {
    let (working, waiting, done) = counts_of(state);
    let terminals: Vec<Value> = state["panes"]
        .as_array()
        .map(|panes| {
            panes
                .iter()
                .map(|pane| {
                    let screen = pane.get("screen").cloned().unwrap_or_else(|| json!([]));
                    // The owner wait is noted on the unit, not on its pane.
                    let note = state["run"]["units"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|u| pane["exit"].is_null() && u["name"] == pane["name"])
                        .filter_map(|u| u["note"].as_str())
                        .find(|n| n.starts_with("waiting on the owner"))
                        .map_or_else(|| pane["note"].clone(), |n| json!(n));
                    json!({
                        "id": pane["id"],
                        "name": pane["name"],
                        "alive": pane["exit"].is_null(),
                        "cols": pane["cols"],
                        "rows": pane["rows"],
                        "exit": pane["exit"],
                        "note": note,
                        "command": pane["command"],
                        "screen": screen,
                        "text": text_of(&screen),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({ "scope": path, "path": path, "terminals": terminals,
        "counts": { "working": working, "waiting_owner": waiting, "done": done } })
}

fn ask(info: Info) -> Option<Value> {
    let client = Client::from_info(info);
    let ping = client.call("ping", json!({})).ok()?;
    if ping["stopping"] == true {
        return None;
    }
    let path = ping["scope"].as_str()?.to_owned();
    let state = client.call("state", json!({ "screens": true })).ok()?;
    Some(scope_entry(&path, &state))
}

/// Every live scope under `home`, grouped, dead ones skipped.
pub fn collect(home: &Path) -> Value {
    let mut infos = Vec::new();
    if let Ok(entries) = std::fs::read_dir(home.join("scopes")) {
        for entry in entries.flatten() {
            let file = info_file(&entry.path());
            if let Ok(text) = std::fs::read_to_string(&file)
                && let Ok(info) = serde_json::from_str::<Info>(&text)
            {
                let at = std::fs::metadata(&file)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                infos.push((at, info));
            }
        }
    }
    // Ask in parallel. A scope that has not answered by the deadline is left
    // out this time; its thread ends by itself at the client's own timeout.
    let (tx, rx) = std::sync::mpsc::channel();
    for (at, info) in infos {
        let tx = tx.clone();
        std::thread::spawn(move || {
            if let Some(entry) = ask(info) {
                let _ = tx.send((at, entry));
            }
        });
    }
    drop(tx);
    let end = Instant::now() + ANSWER_BY;
    let mut found: Vec<(SystemTime, Value)> = Vec::new();
    while let Ok(one) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        found.push(one);
    }
    // Newest runs first, so a fresh scope shows at the top without a reload.
    found.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1["path"].as_str().cmp(&b.1["path"].as_str()))
    });
    let mut seen = HashSet::new();
    let mut scopes = Vec::new();
    let (mut working, mut waiting, mut done) = (0u64, 0u64, 0u64);
    for (_, scope) in found {
        if seen.insert(scope["path"].as_str().unwrap_or("").to_owned()) {
            working += scope["counts"]["working"].as_u64().unwrap_or(0);
            waiting += scope["counts"]["waiting_owner"].as_u64().unwrap_or(0);
            done += scope["counts"]["done"].as_u64().unwrap_or(0);
            scopes.push(scope);
        }
    }
    json!({ "scopes": scopes,
        "counts": { "working": working, "waiting_owner": waiting, "done": done } })
}

fn respond(req: tiny_http::Request, status: u16, content_type: &str, body: String) {
    let mut response = Response::from_string(body).with_status_code(status);
    if let Ok(header) = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()) {
        response = response.with_header(header);
    }
    let _ = req.respond(response);
}

/// Record the running hub under `home` so a second start reuses it.
/// The record holds the hub token, so it is owner-only where the OS allows.
pub fn record_hub(home: &Path, port: u16, token: &str) -> Result<(), String> {
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let path = home.join("hub.json");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    let body = json!({ "port": port, "token": token, "pid": std::process::id() });
    file.write_all(body.to_string().as_bytes())
        .map_err(|e| e.to_string())
}

/// The recorded hub's address, only while it still answers its own token.
pub fn live_hub(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join("hub.json")).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    let port = u16::try_from(record["port"].as_u64()?)
        .ok()
        .filter(|p| *p != 0)?;
    let token = record["token"].as_str().filter(|t| !t.is_empty())?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = stream.set_read_timeout(Some(ANSWER_BY + Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let request = format!(
        "POST /v1/all HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nx-h1-token: {token}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    );
    stream.write_all(request.as_bytes()).ok()?;
    // Only the status line matters: the body is never decoded.
    let mut head = [0u8; 12]; // "HTTP/1.1 200"
    stream.read_exact(&mut head).ok()?;
    head.ends_with(b" 200")
        .then(|| format!("http://127.0.0.1:{port}/#t={token}"))
}

fn reuse(url: &str, print: bool, open: &dyn Fn(&str) -> Result<(), String>) -> Result<(), String> {
    println!("{url}");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    if !print && let Err(e) = open(url) {
        eprintln!("cannot open a browser ({e}); use: {url}");
    }
    Ok(())
}

/// Serve the hub in the foreground on 127.0.0.1 until stopped. The first
/// line on stdout is the address, token included; without `print` the
/// browser is opened on it too.
pub fn serve(print: bool, open: &dyn Fn(&str) -> Result<(), String>) -> Result<(), String> {
    let home = scope::home();
    // One long-lived instance: a second start reuses the first.
    if let Some(url) = live_hub(&home) {
        return reuse(&url, print, open);
    }
    std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    let lock_file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("hub.lock"))
        .map_err(|e| e.to_string())?;
    if lock_file.try_lock().is_err() {
        for _ in 0..50 {
            if let Some(url) = live_hub(&home) {
                return reuse(&url, print, open);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        return Err("h1 canvas --all is already starting".to_owned());
    }
    let _hub_lock = lock_file;
    let server = Server::http("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = server.server_addr().to_ip().ok_or("no address")?.port();
    let mut random = [0u8; 24];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let url = format!("http://127.0.0.1:{port}/#t={token}");
    if let Err(e) = record_hub(&home, port, &token) {
        eprintln!("cannot record the hub for reuse ({e})");
    }
    println!("{url}");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    if !print && let Err(e) = open(&url) {
        eprintln!("cannot open a browser ({e}); use: {url}");
    }
    for mut req in server.incoming_requests() {
        let raw = req.url().to_owned();
        let path = raw.split('?').next().unwrap_or("");
        if *req.method() == Method::Get && path == "/" {
            respond(req, 200, "text/html; charset=utf-8", PAGE.to_owned());
        } else if *req.method() == Method::Post && path == "/v1/all" {
            let given = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("x-h1-token"))
                .map(|h| h.value.as_str().to_owned());
            let mut sink = Vec::new();
            let _ = req.as_reader().take(64 * 1024).read_to_end(&mut sink);
            if token_ok(given.as_deref(), &token) {
                respond(req, 200, "application/json", collect(&home).to_string());
            } else {
                respond(
                    req,
                    403,
                    "application/json",
                    json!({ "error": "bad token" }).to_string(),
                );
            }
        } else {
            respond(
                req,
                404,
                "application/json",
                json!({ "error": "not found" }).to_string(),
            );
        }
    }
    Ok(())
}
