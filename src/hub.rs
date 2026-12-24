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
use std::path::Path;
use tiny_http::{Header, Method, Response, Server};

const PAGE: &str = include_str!("hub.html");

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

/// One scope as the page sees it: its path and its terminals.
pub fn scope_entry(path: &str, state: &Value) -> Value {
    let terminals: Vec<Value> = state["panes"]
        .as_array()
        .map(|panes| {
            panes
                .iter()
                .map(|pane| {
                    let screen = pane.get("screen").cloned().unwrap_or_else(|| json!([]));
                    json!({
                        "id": pane["id"],
                        "name": pane["name"],
                        "alive": pane["exit"].is_null(),
                        "cols": pane["cols"],
                        "rows": pane["rows"],
                        "exit": pane["exit"],
                        "note": pane["note"],
                        "command": pane["command"],
                        "screen": screen,
                        "text": text_of(&screen),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({ "scope": path, "path": path, "terminals": terminals })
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
                infos.push(info);
            }
        }
    }
    // Ask in parallel: one hung or dead daemon must not stall the rest.
    let mut scopes: Vec<Value> = std::thread::scope(|s| {
        let handles: Vec<_> = infos
            .into_iter()
            .map(|info| s.spawn(move || ask(info)))
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok().flatten())
            .collect()
    });
    scopes.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let mut seen = HashSet::new();
    scopes.retain(|scope| seen.insert(scope["path"].as_str().unwrap_or("").to_owned()));
    json!({ "scopes": scopes })
}

fn respond(req: tiny_http::Request, status: u16, content_type: &str, body: String) {
    let mut response = Response::from_string(body).with_status_code(status);
    if let Ok(header) = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()) {
        response = response.with_header(header);
    }
    let _ = req.respond(response);
}

/// Serve the hub in the foreground on 127.0.0.1 until stopped. The first
/// line on stdout is the address, token included; without `print` the
/// browser is opened on it too.
pub fn serve(print: bool, open: &dyn Fn(&str) -> Result<(), String>) -> Result<(), String> {
    let server = Server::http("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = server.server_addr().to_ip().ok_or("no address")?.port();
    let mut random = [0u8; 24];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let url = format!("http://127.0.0.1:{port}/#t={token}");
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
                respond(
                    req,
                    200,
                    "application/json",
                    collect(&scope::home()).to_string(),
                );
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
