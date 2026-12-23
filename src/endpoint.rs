//! The pool's address, /mcp/<name>, and the token each unit uses there.

use crate::mcp::{Pool, Reply};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Response};

fn digest(key: &[u8], payload: &str) -> String {
    let mut inner = Sha256::new();
    inner.update(key);
    inner.update([0]);
    inner.update(payload.as_bytes());
    Sha256::digest(inner.finalize())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn token(key: &[u8], unit: &str, names: &[String]) -> String {
    let payload = format!("{unit}|{}", names.join(","));
    format!("{payload}|{}", digest(key, &payload))
}

/// The unit and name list a token carries, when its signature checks out.
/// The comparison runs the same however the given signature differs.
fn signed(key: &[u8], token: &str) -> Option<(String, String)> {
    let (payload, given) = token.rsplit_once('|')?;
    let expected = digest(key, payload);
    let mut diff = given.len() ^ expected.len();
    for i in 0..given.len().max(expected.len()) {
        let a = given.as_bytes().get(i).copied().unwrap_or(0);
        let b = expected.as_bytes().get(i).copied().unwrap_or(0);
        diff |= usize::from(a ^ b);
    }
    if diff != 0 {
        return None;
    }
    let (unit, names) = payload.rsplit_once('|')?;
    Some((unit.to_owned(), names.to_owned()))
}

pub fn unit_of(key: &[u8], token: &str, name: &str) -> Option<String> {
    let (unit, names) = signed(key, token)?;
    if !names.is_empty() && names.split(',').any(|n| n == name) {
        Some(unit)
    } else {
        None
    }
}

#[derive(Default)]
pub(crate) struct Callers {
    units: HashSet<String>,
    sessions: HashMap<String, (String, Vec<String>)>,
}

pub(crate) fn caller(
    callers: &Callers,
    token_unit: &str,
    server: &str,
    message: &Value,
) -> Option<String> {
    if !callers.units.contains(token_unit)
        || message.get("method").and_then(Value::as_str) != Some("tools/call")
    {
        return Some(token_unit.to_owned());
    }
    let Some(sid) = message
        .pointer("/params/_meta/ai.opencode~1sessionID")
        .and_then(Value::as_str)
    else {
        return Some(token_unit.to_owned());
    };
    let (unit, names) = callers.sessions.get(sid)?;
    if server == "h1" || names.iter().any(|name| name == server) {
        Some(unit.clone())
    } else {
        None
    }
}

pub struct Endpoint {
    pub port: u16,
    key: [u8; 32],
    pool: Mutex<Option<Arc<Pool>>>,
    callers: Mutex<Callers>,
}

impl Endpoint {
    pub fn new(port: u16) -> Result<Endpoint, String> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| e.to_string())?;
        Ok(Endpoint {
            port,
            key,
            pool: Mutex::new(None),
            callers: Mutex::new(Callers::default()),
        })
    }

    pub fn set(&self, pool: Option<Pool>) {
        *self.pool.lock().expect("endpoint pool lock") = pool.map(Arc::new);
        *self.callers.lock().expect("endpoint callers lock") = Callers::default();
    }

    pub fn pool(&self) -> Option<Arc<Pool>> {
        self.pool.lock().expect("endpoint pool lock").clone()
    }

    pub fn token(&self, unit: &str, names: &[String]) -> String {
        token(&self.key, unit, names)
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    /// The unit a token was made for, whatever names it also carries.
    pub fn unit(&self, token: &str) -> Option<String> {
        signed(&self.key, token).map(|(unit, _)| unit)
    }

    pub fn unit_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1/unit", self.port)
    }

    /// A unit that shares an agent process. From here on its token is not proof
    /// of who calls: a tool call has to name a session that `bind` knows.
    pub fn share(&self, unit: &str) {
        let mut callers = self.callers.lock().expect("endpoint callers lock");
        callers.units.insert(unit.to_owned());
    }

    pub fn bind(&self, sid: String, unit: String, names: Vec<String>) {
        let mut callers = self.callers.lock().expect("endpoint callers lock");
        callers.units.insert(unit.clone());
        callers.sessions.insert(sid, (unit, names));
    }

    pub fn drop_unit(&self, unit: &str) {
        self.callers
            .lock()
            .expect("endpoint callers lock")
            .sessions
            .retain(|_, (session_unit, _)| *session_unit != unit);
        if let Some(pool) = self.pool() {
            pool.drop_unit(unit);
        }
    }

    pub fn serve(&self, req: tiny_http::Request, name: &str, secrets: &[String]) {
        let pool = self.pool();
        answer(
            req,
            name,
            &self.key,
            pool.as_deref(),
            secrets,
            &self.callers,
        );
    }

    /// H1's own MCP server: one `done` tool, the bearer token naming the unit.
    pub fn serve_own(
        &self,
        mut req: tiny_http::Request,
        call: impl FnOnce(&str, &str, &Value) -> Result<String, String>,
    ) {
        if req.headers().iter().any(|h| h.field.equiv("Origin")) {
            return empty(req, 403);
        }
        if *req.method() != Method::Post {
            let response = Response::empty(405).with_header(header("Allow", "POST"));
            let _ = req.respond(response);
            return;
        }
        let bearer = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
            .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
            .map(str::to_owned);
        let Some(unit) = bearer.and_then(|t| unit_of(&self.key, &t, "h1")) else {
            return empty(req, 401);
        };
        let mut raw = Vec::new();
        let read = req.as_reader().take(1024 * 1024).read_to_end(&mut raw);
        let message = read
            .ok()
            .and_then(|_| serde_json::from_slice::<Value>(&raw).ok())
            .filter(Value::is_object);
        let Some(message) = message else {
            return empty(req, 400);
        };
        let resolved = {
            let callers = self.callers.lock().expect("endpoint callers lock");
            caller(&callers, &unit, "h1", &message)
        };
        let Some(unit) = resolved else {
            return unknown_caller(req, &message);
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        if method.starts_with("notifications/") {
            return empty(req, 202);
        }
        let reply = match method {
            "initialize" => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": message
                        .get("params")
                        .and_then(|p| p.get("protocolVersion"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "h1", "version": env!("CARGO_PKG_VERSION") },
                },
            }),
            "ping" => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": [{
                    "name": "done",
                    "description": "Report that your work is finished.",
                    "inputSchema": { "type": "object", "properties": {} },
                }, {
                    "name": "note",
                    "description": "Keep a note for whoever continues this job.",
                    "inputSchema": {
                        "type": "object",
                        "properties": { "text": { "type": "string" } },
                        "required": ["text"],
                    },
                }] },
            }),
            "tools/call"
                if matches!(
                    message
                        .get("params")
                        .and_then(|p| p.get("name"))
                        .and_then(Value::as_str),
                    Some("done" | "note")
                ) =>
            {
                let params = &message["params"];
                let tool = params["name"].as_str().unwrap_or_default();
                let (text, is_error) = match call(&unit, tool, &params["arguments"]) {
                    Ok(text) => (text, false),
                    Err(text) => (text, true),
                };
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": is_error,
                    },
                })
            }
            _ => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "method not found" },
            }),
        };
        let response = Response::from_string(reply.to_string())
            .with_status_code(200)
            .with_header(header("Content-Type", "application/json"))
            .with_chunked_threshold(usize::MAX);
        let _ = req.respond(response);
    }
}

fn unknown_caller(req: tiny_http::Request, message: &Value) {
    let reply = serde_json::json!({
        "jsonrpc": "2.0",
        "id": message.get("id").cloned().unwrap_or(Value::Null),
        "error": {
            "code": -32000,
            "message": "h1 cannot tell which unit is calling, or it may not use this server",
        },
    });
    let response = Response::from_string(reply.to_string())
        .with_status_code(200)
        .with_header(header("Content-Type", "application/json"))
        .with_chunked_threshold(usize::MAX);
    let _ = req.respond(response);
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static header")
}

fn empty(req: tiny_http::Request, status: u16) {
    let _ = req.respond(Response::empty(status));
}

/// Answer one /mcp/<name> request. Runs on the request's own thread, never the core thread.
pub(crate) fn answer(
    mut req: tiny_http::Request,
    name: &str,
    key: &[u8],
    pool: Option<&Pool>,
    secrets: &[String],
    callers: &Mutex<Callers>,
) {
    if req.headers().iter().any(|h| h.field.equiv("Origin")) {
        return empty(req, 403);
    }
    if *req.method() != Method::Post {
        let response = Response::empty(405).with_header(header("Allow", "POST"));
        let _ = req.respond(response);
        return;
    }
    let bearer = req
        .headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))
        .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
        .map(str::to_owned);
    let Some(unit) = bearer.and_then(|t| unit_of(key, &t, name)) else {
        return empty(req, 401);
    };
    let Some(pool) = pool else {
        return empty(req, 404);
    };
    let mut raw = Vec::new();
    let read = req.as_reader().take(1024 * 1024).read_to_end(&mut raw);
    let message = read
        .ok()
        .and_then(|_| serde_json::from_slice::<Value>(&raw).ok())
        .filter(Value::is_object);
    let Some(message) = message else {
        return empty(req, 400);
    };
    let resolved = {
        let callers = callers.lock().expect("endpoint callers lock");
        caller(&callers, &unit, name, &message)
    };
    let Some(unit) = resolved else {
        return unknown_caller(req, &message);
    };
    let accepts_sse = req.headers().iter().any(|h| {
        h.field.equiv("Accept")
            && h.value
                .as_str()
                .to_ascii_lowercase()
                .contains("text/event-stream")
    });
    let is_tool_call = message.get("method").and_then(Value::as_str) == Some("tools/call");
    let id = if accepts_sse && is_tool_call {
        message.get("id").cloned()
    } else {
        None
    };
    if let Some(id) = id {
        return answer_streaming(req, name, pool, &unit, id, message, secrets);
    }
    respond_reply(req, pool.handle(name, &unit, message, &mut |_| {}), secrets);
}

fn respond_reply(req: tiny_http::Request, reply: Reply, secrets: &[String]) {
    match reply {
        Reply::Json(value) => {
            let response = Response::from_string(crate::daemon::redact(value, secrets).to_string())
                .with_status_code(200)
                .with_header(header("Content-Type", "application/json"))
                .with_chunked_threshold(usize::MAX);
            let _ = req.respond(response);
        }
        Reply::Accepted => empty(req, 202),
        Reply::NotFound => empty(req, 404),
    }
}

enum StreamMsg {
    Progress(Value),
    Final(Reply),
}

fn data_piece(value: Value, secrets: &[String]) -> String {
    format!("data: {}\n\n", crate::daemon::redact(value, secrets))
}

fn write_chunk(writer: &mut dyn Write, piece: &str) -> std::io::Result<()> {
    writer.write_all(format!("{:x}\r\n{piece}\r\n", piece.len()).as_bytes())?;
    writer.flush()
}

/// The caller is gone: cancel, and keep cancelling every 5 seconds until the handler returns.
fn await_cancelled(
    pool: &Pool,
    name: &str,
    unit: &str,
    id: &Value,
    rx: &mpsc::Receiver<StreamMsg>,
) {
    pool.cancel(name, unit, id);
    let mut last = Instant::now();
    loop {
        let remaining = Duration::from_secs(5).saturating_sub(last.elapsed());
        if remaining.is_zero() {
            pool.cancel(name, unit, id);
            last = Instant::now();
            continue;
        }
        match rx.recv_timeout(remaining) {
            Ok(StreamMsg::Progress(_)) => {}
            Ok(StreamMsg::Final(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                pool.cancel(name, unit, id);
                last = Instant::now();
            }
        }
    }
}

/// A tools/call whose caller accepts SSE: plain JSON if it finishes quietly within
/// 5 seconds, otherwise an event stream whose failed writes reveal a hang-up.
fn answer_streaming(
    req: tiny_http::Request,
    name: &str,
    pool: &Pool,
    unit: &str,
    id: Value,
    message: Value,
    secrets: &[String],
) {
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<StreamMsg>();
        let progress_tx = tx.clone();
        scope.spawn(move || {
            let reply = pool.handle(name, unit, message, &mut |value| {
                let _ = progress_tx.send(StreamMsg::Progress(value));
            });
            let _ = tx.send(StreamMsg::Final(reply));
        });
        let first = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(StreamMsg::Final(reply)) => return respond_reply(req, reply, secrets),
            Ok(StreamMsg::Progress(value)) => data_piece(value, secrets),
            Err(mpsc::RecvTimeoutError::Timeout) => ": wait\n\n".to_owned(),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let mut writer = req.into_writer();
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\n\r\n";
        if writer.write_all(head.as_bytes()).is_err() || write_chunk(&mut *writer, &first).is_err()
        {
            return await_cancelled(pool, name, unit, &id, &rx);
        }
        loop {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(StreamMsg::Progress(value)) => {
                    if write_chunk(&mut *writer, &data_piece(value, secrets)).is_err() {
                        return await_cancelled(pool, name, unit, &id, &rx);
                    }
                }
                Ok(StreamMsg::Final(reply)) => {
                    if let Reply::Json(value) = reply
                        && write_chunk(&mut *writer, &data_piece(value, secrets)).is_err()
                    {
                        return;
                    }
                    let _ = writer.write_all(b"0\r\n\r\n");
                    let _ = writer.flush();
                    return;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if write_chunk(&mut *writer, ": wait\n\n").is_err() {
                        return await_cancelled(pool, name, unit, &id, &rx);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = writer.write_all(b"0\r\n\r\n");
                    let _ = writer.flush();
                    return;
                }
            }
        }
    });
}
