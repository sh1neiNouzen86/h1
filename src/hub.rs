//! One window over every live scope: `h1 canvas --all`.
//!
//! It serves the canvas page in a mode that only looks. It reads the daemon
//! records under `scope::home()/scopes/`, lists the daemons that answer and,
//! for the run the page has picked, passes on that daemon's state and feed.
//! Those two requests are all it passes on: a dead scope is skipped, no daemon
//! is started by looking and none can be told anything. Daemon tokens are used
//! here, server-side, and never reach the page.

use crate::client::{Client, Info, info_file};
use crate::scope;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};
use tiny_http::{Header, Method, Response, Server};

/// How long one refresh of the list waits for the daemons.
const ANSWER_BY: Duration = Duration::from_secs(2);

/// The canvas page, marked as the one that only looks, its list open.
pub fn page() -> String {
    crate::daemon::CANVAS.replacen("<body>", "<body class=\"all list\">", 1)
}

pub fn token_ok(given: Option<&str>, token: &str) -> bool {
    !token.is_empty() && given == Some(token)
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

/// One scope as the list shows it: where it is, its plan and how it stands.
fn scope_entry(path: &str, state: &Value) -> Value {
    let (working, waiting, done) = counts_of(state);
    json!({ "path": path, "file": state["run"]["file"],
        "counts": { "working": working, "waiting_owner": waiting, "done": done } })
}

fn ask(info: Info) -> Option<Value> {
    let client = Client::from_info(info);
    let ping = client.call("ping", json!({})).ok()?;
    if ping["stopping"] == true {
        return None;
    }
    let path = ping["scope"].as_str()?.to_owned();
    let state = client.call("state", json!({})).ok()?;
    Some(scope_entry(&path, &state))
}

/// Every daemon on record under `home`, newest first.
fn records(home: &Path) -> Vec<(SystemTime, Info)> {
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(home.join("scopes")) {
        for entry in entries.flatten() {
            let file = info_file(&entry.path());
            if let Ok(text) = std::fs::read_to_string(&file)
                && let Ok(info) = serde_json::from_str::<Info>(&text)
            {
                let at = std::fs::metadata(&file)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                found.push((at, info));
            }
        }
    }
    found.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    found
}

/// Every live scope under `home`, grouped, dead ones skipped.
pub fn collect(home: &Path) -> Value {
    // Ask in parallel. A scope that has not answered by the deadline is left
    // out this time; its thread ends by itself at the client's own timeout.
    let (tx, rx) = std::sync::mpsc::channel();
    for (at, info) in records(home) {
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

/// What the page may ask about one run: the two requests that only read, each
/// with only the fields it reads. A state also names the daemon that gave it,
/// so the page can tell a run that was started again.
pub fn look(home: &Path, what: &str, asked: &Value) -> Result<Value, String> {
    let fields: &[&str] = match what {
        "state" => &["known", "screens", "since", "want"],
        "feed" => &[],
        _ => return Err("not found".to_owned()),
    };
    let run = asked["run"].as_str().ok_or("`run` is missing")?;
    let body: Map<String, Value> = fields
        .iter()
        .filter_map(|&key| Some((key.to_owned(), asked.get(key)?.clone())))
        .collect();
    // The path only picks among the records: nothing is opened by its name.
    records(home)
        .into_iter()
        .filter(|(_, info)| info.scope.to_str() == Some(run))
        .find_map(|(_, info)| {
            let daemon = info.pid;
            let mut reply = Client::from_info(info)
                .call(what, Value::Object(body.clone()))
                .ok()?;
            if what == "state" {
                reply["daemon"] = json!(daemon);
            }
            Some(reply)
        })
        .ok_or_else(|| "this run is no longer live".to_owned())
}

fn respond(req: tiny_http::Request, status: u16, content_type: &str, body: String) {
    let mut response = Response::from_string(body).with_status_code(status);
    for (name, value) in [
        ("Content-Type", content_type),
        ("Cache-Control", "no-store"),
    ] {
        if let Ok(header) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response = response.with_header(header);
        }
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
    for req in server.incoming_requests() {
        let (token, home) = (token.clone(), home.clone());
        // A hung daemon must not hold up the requests behind this one.
        std::thread::spawn(move || answer(req, &token, &home));
    }
    Ok(())
}

fn answer(mut req: tiny_http::Request, token: &str, home: &Path) {
    let raw = req.url().to_owned();
    let path = raw.split('?').next().unwrap_or("");
    if *req.method() == Method::Get && path == "/" {
        respond(req, 200, "text/html; charset=utf-8", page());
        return;
    }
    let what = path
        .strip_prefix("/v1/")
        .filter(|what| matches!(*what, "all" | "state" | "feed"));
    let (status, body) = match what {
        Some(what) if *req.method() == Method::Post => {
            let given = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("x-h1-token"))
                .map(|h| h.value.as_str().to_owned());
            let mut raw = Vec::new();
            let _ = req.as_reader().take(64 * 1024).read_to_end(&mut raw);
            if !token_ok(given.as_deref(), token) {
                (403, json!({ "error": "bad token" }))
            } else if what == "all" {
                (200, collect(home))
            } else {
                let asked = serde_json::from_slice(&raw).unwrap_or(Value::Null);
                match look(home, what, &asked) {
                    Ok(reply) => (200, reply),
                    Err(e) => (404, json!({ "error": e })),
                }
            }
        }
        _ => (404, json!({ "error": "not found" })),
    };
    respond(req, status, "application/json", body.to_string());
}
