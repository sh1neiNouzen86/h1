//! Optional loopback HTTP + RFC 6455 WebSocket status & push event endpoint for `h1 daemon`.
//!
//! Security:
//! - Defaults strictly to `127.0.0.1` loopback (publishable over Tailscale/Gatehouse).
//! - Refuses non-loopback bind addresses unless a non-empty bearer token is configured via `--token-env`.
//! - When a bearer token is configured, every `/v1/*` API & WebSocket request and the
//!   `/battlefield` canvas page require `Authorization: Bearer <token>`
//!   (or `?token=<token>` for browser navigation and WebSocket upgrades).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use serde_json::json;

use crate::daemon::DaemonState;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Validate bind address & token policy before opening the socket.
pub(crate) fn validate_bind(addr: SocketAddr, token: Option<&str>) -> Result<()> {
    let has_token = token.is_some_and(|t| !t.trim().is_empty());
    if !addr.ip().is_loopback() && !has_token {
        return Err(anyhow!(
            "refusing to bind HTTP endpoint on non-loopback address {addr} without a bearer token (use 127.0.0.1:<port> or pass --token-env VAR)"
        ));
    }
    Ok(())
}

/// Spawn the background HTTP + WebSocket listener thread owned by `h1 daemon`.
pub(crate) fn start(
    bind_addr: &str,
    token: Option<String>,
    state: Arc<DaemonState>,
    plan: crate::plan_overlay::PlanOverlay,
) -> Result<SocketAddr> {
    let addr: SocketAddr = bind_addr.parse().with_context(|| {
        format!("invalid --http address {bind_addr:?} (expected IP:PORT, e.g. 127.0.0.1:7431)")
    })?;
    validate_bind(addr, token.as_deref())?;
    let listener = TcpListener::bind(addr)
        .with_context(|| format!("failed to bind HTTP endpoint on {addr}"))?;
    let bound = listener.local_addr()?;
    listener.set_nonblocking(true)?;

    thread::spawn(move || {
        while !state.is_stopped() {
            match listener.accept() {
                Ok((stream, _peer)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let state = state.clone();
                    let token = token.clone();
                    let plan = plan.clone();
                    thread::spawn(move || {
                        let _ = handle_http(stream, &state, token.as_deref(), &plan);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });
    Ok(bound)
}

fn auth_required(path: &str) -> bool {
    path.starts_with("/v1/")
        || path.starts_with("/api/")
        || path == "/battlefield"
        || path == "/battlefield/classic"
        || path == "/terminals"
        || path == "/canvas"
        || path == "/canvas.js"
        || path == "/canvas_mirror.js"
        || path == "/canvas_interact.js"
        || path == "/canvas_view_switch.js"
        || path == "/canvas_links.js"
}

/// Session name from a read-only `/v1/screen/<session>` path, percent-decoded.
fn screen_route_name(path: &str) -> Option<String> {
    let raw = path.strip_prefix("/v1/screen/")?;
    if raw.is_empty() || raw.contains('/') {
        return None;
    }
    percent_decode(raw)
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = raw.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn static_route(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/" => Some(("text/html; charset=utf-8", DASHBOARD_HTML.as_bytes())),
        "/battlefield" => Some(("text/html; charset=utf-8", FIELD_HTML.as_bytes())),
        "/battlefield/classic" => Some(("text/html; charset=utf-8", BATTLEFIELD_HTML.as_bytes())),
        "/terminals" => Some(("text/html; charset=utf-8", TERMINALS_HTML.as_bytes())),
        "/canvas" => Some(("text/html; charset=utf-8", CANVAS_HTML.as_bytes())),
        "/canvas.js" => Some(("text/javascript; charset=utf-8", CANVAS_JS.as_bytes())),
        "/canvas_mirror.js" => Some((
            "text/javascript; charset=utf-8",
            CANVAS_MIRROR_JS.as_bytes(),
        )),
        "/canvas_links.js" => Some((
            "text/javascript; charset=utf-8",
            include_str!("canvas_links.js").as_bytes(),
        )),
        "/canvas_interact.js" => Some((
            "text/javascript; charset=utf-8",
            CANVAS_INTERACT_JS.as_bytes(),
        )),
        "/canvas_view_switch.js" => Some((
            "text/javascript; charset=utf-8",
            include_str!("canvas_view_switch.js").as_bytes(),
        )),
        _ => None,
    }
}

fn handle_http(
    mut stream: TcpStream,
    state: &Arc<DaemonState>,
    token: Option<&str>,
    plan: &crate::plan_overlay::PlanOverlay,
) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_http(&mut stream, "400 Bad Request", "text/plain", b"bad request");
    }
    let method = parts[0];
    let raw_target = parts[1];
    let (path, query) = raw_target
        .split_once('?')
        .map(|(p, q)| (p, Some(q)))
        .unwrap_or((raw_target, None));

    let mut headers = std::collections::BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    if path == "/health" {
        let body = serde_json::to_vec(&json!({
            "ok": true,
            "node": crate::mesh::local_node_name(),
            "sessions": state.session_count(),
        }))?;
        return write_http(&mut stream, "200 OK", "application/json", &body);
    }

    // Auth check for protected routes whenever a bearer token is configured.
    if let Some(expected) = token.filter(|t| !t.is_empty())
        && auth_required(path)
        && !check_auth(&headers, query, expected)
    {
        return write_http(
            &mut stream,
            "401 Unauthorized",
            "application/json",
            br#"{"ok":false,"error":"unauthorized"}"#,
        );
    }

    if method == "POST" && path == "/api/tiles" {
        let len = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0)
            .min(1 << 16);
        let mut body = vec![0u8; len];
        if reader.read_exact(&mut body).is_err() {
            return write_http(
                &mut stream,
                "400 Bad Request",
                "application/json",
                br#"{"ok":false}"#,
            );
        }
        return match serde_json::from_slice::<crate::canvas_spawn::SpawnRequest>(&body) {
            Ok(req) => match crate::canvas_spawn::validate(&req) {
                Ok(command) => {
                    if !crate::daemon::is_running() {
                        return write_http(
                            &mut stream,
                            "503 Service Unavailable",
                            "application/json",
                            br#"{"ok":false,"error":"h1 daemon is not running"}"#,
                        );
                    }
                    let open = crate::canvas_spawn::open_request(&req.name, command, req.cwd);
                    match crate::daemon::open_session_via_daemon(&open) {
                        Ok(_) => {
                            let b = serde_json::to_vec(&json!({ "ok": true, "id": req.name }))
                                .map_err(std::io::Error::from)?;
                            write_http(&mut stream, "200 OK", "application/json", &b)
                        }
                        Err(e) => write_http(
                            &mut stream,
                            "400 Bad Request",
                            "application/json",
                            format!(
                                "{{\"ok\":false,\"error\":{}}}",
                                serde_json::to_string(&e.to_string()).unwrap_or_default()
                            )
                            .as_bytes(),
                        ),
                    }
                }
                Err(e) => write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    format!(
                        "{{\"ok\":false,\"error\":{}}}",
                        serde_json::to_string(&e).unwrap_or_default()
                    )
                    .as_bytes(),
                ),
            },
            Err(_) => write_http(
                &mut stream,
                "400 Bad Request",
                "application/json",
                br#"{"ok":false,"error":"invalid json body"}"#,
            ),
        };
    }

    if method == "POST" && path == "/v1/canvas/layout" {
        let len = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0)
            .min(1 << 20);
        let mut body = vec![0u8; len];
        if reader.read_exact(&mut body).is_err() {
            return write_http(
                &mut stream,
                "400 Bad Request",
                "application/json",
                br#"{"ok":false,"error":"truncated body"}"#,
            );
        }
        return match serde_json::from_slice::<crate::canvas_layout::Layout>(&body) {
            Ok(layout) => {
                let res = layout.save(&crate::canvas_layout::layout_path());
                let body =
                    serde_json::to_vec(&json!({ "ok": res.is_ok() })).map_err(std::io::Error::from);
                write_http(&mut stream, "200 OK", "application/json", &body?)
            }
            Err(e) => write_http(
                &mut stream,
                "400 Bad Request",
                "application/json",
                format!(
                    "{{\"ok\":false,\"error\":{}}}",
                    serde_json::to_string(&e.to_string()).unwrap_or_default()
                )
                .as_bytes(),
            ),
        };
    }

    if method != "GET" {
        return write_http(
            &mut stream,
            "405 Method Not Allowed",
            "application/json",
            br#"{"ok":false,"error":"method not allowed"}"#,
        );
    }

    if path.starts_with("/v1/screen/") {
        return match screen_route_name(path).and_then(|name| state.screen_json(&name)) {
            Some(screen) => {
                let body = serde_json::to_vec(&screen)?;
                write_http(&mut stream, "200 OK", "application/json", &body)
            }
            None => write_http(
                &mut stream,
                "404 Not Found",
                "application/json",
                br#"{"ok":false,"error":"no such session"}"#,
            ),
        };
    }

    match path {
        "/" | "/battlefield" | "/terminals" | "/canvas" | "/canvas.js" => {
            let (content_type, body) = static_route(path).expect("static route");
            write_http(&mut stream, "200 OK", content_type, body)
        }
        "/v1/canvas/layout" => {
            let layout = crate::canvas_layout::Layout::load(&crate::canvas_layout::layout_path());
            let body = serde_json::to_vec(&layout)?;
            write_http(&mut stream, "200 OK", "application/json", &body)
        }
        "/v1/sessions" => {
            let body = serde_json::to_vec(&state.sessions_json())?;
            write_http(&mut stream, "200 OK", "application/json", &body)
        }
        "/v1/map" => {
            let options = crate::agents::ScanOptions {
                probe: true,
                stalled_ms: 30_000,
            };
            let agents = crate::agents::scan(&options);
            let entries = crate::session::entries();
            let (edges, _) = crate::relations::all_edges();
            let generated_at = crate::agents::registry_now(Vec::new())
                .generated_at
                .unwrap_or_default();
            let map = crate::map::build_map(&agents, &entries, &edges, plan.spec(), generated_at);
            let body = serde_json::to_vec(&map)?;
            write_http(&mut stream, "200 OK", "application/json", &body)
        }
        "/v1/events" => serve_sse(&mut stream, state),
        p if p.starts_with("/v1/chat") => serve_panels_chat(&mut stream, query),
        "/v1/logs" => serve_panels_logs(&mut stream, query, state),
        "/v1/trace" => serve_panels_trace(&mut stream, query),
        "/v1/edits" => serve_panels_edits(&mut stream, query),
        "/v1/ws" => serve_websocket(&mut stream, &headers, state),
        _ => write_http(
            &mut stream,
            "404 Not Found",
            "application/json",
            br#"{"ok":false,"error":"not found"}"#,
        ),
    }
}

fn check_auth(
    headers: &std::collections::BTreeMap<String, String>,
    query: Option<&str>,
    expected: &str,
) -> bool {
    if let Some(auth) = headers.get("authorization")
        && let Some(bearer) = auth.strip_prefix("Bearer ")
        && constant_time_eq(bearer.trim().as_bytes(), expected.as_bytes())
    {
        return true;
    }
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "token"
                && constant_time_eq(v.as_bytes(), expected.as_bytes())
            {
                return true;
            }
        }
    }
    false
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

fn serve_sse(stream: &mut TcpStream, state: &Arc<DaemonState>) -> Result<()> {
    let _ = stream.set_read_timeout(None);
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n"
    )?;
    stream.flush()?;
    let (tx, rx) = mpsc::channel();
    state.hub().add_event_sub(Vec::new(), tx);
    while !state.is_stopped() {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(frame) => {
                let payload = serde_json::to_string(&frame)?;
                if write!(stream, "data: {payload}\n\n").is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

/// Agent name from a `?agent=` query parameter.
fn panels_agent(query: Option<&str>) -> Option<String> {
    query?.split('&').find_map(|pair| {
        pair.split_once("=")
            .filter(|(k, _)| *k == "agent")
            .map(|(_, v)| v.to_string())
            .filter(|v| !v.is_empty())
    })
}

fn panels_404(stream: &mut TcpStream) -> Result<()> {
    write_http(
        stream,
        "404 Not Found",
        "application/json",
        br#"{"ok":false,"error":"no such agent"}"#,
    )
}

/// GET /v1/chat?agent=&before=&limit= - paged chat history, newest last, redacted.
fn serve_panels_chat(stream: &mut TcpStream, query: Option<&str>) -> Result<()> {
    match crate::panels::http::chat_query(query) {
        Ok(q) => {
            let json =
                crate::panels::http::chat_json(&q.agent, &q).map_err(|e| anyhow!("chat: {e}"))?;
            write_http(stream, "200 OK", "application/json", json.as_bytes())
        }
        Err(e) => write_http(stream, e.status(), "application/json", e.body().as_bytes()),
    }
}

/// GET /v1/logs?agent= - SSE tail of the agent's newest transcript, redacted.
fn serve_panels_logs(
    stream: &mut TcpStream,
    query: Option<&str>,
    state: &Arc<DaemonState>,
) -> Result<()> {
    let Some(agent) = panels_agent(query) else {
        return write_http(
            stream,
            "400 Bad Request",
            "application/json",
            br#"{"ok":false,"error":"agent required"}"#,
        );
    };
    let Some(cwd) = crate::panels::http::agent_cwd(&agent) else {
        return panels_404(stream);
    };
    let files = crate::panels::http::transcript_paths(&cwd);
    let Some(path) = files.last() else {
        return write_http(
            stream,
            "404 Not Found",
            "application/json",
            br#"{"ok":false,"error":"no transcript yet"}"#,
        );
    };
    stream.set_read_timeout(None)?;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n"
    )?;
    stream.flush()?;
    let mut offset = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut idle = 0u32;
    while !state.is_stopped() {
        let (body, next) = crate::panels::sse::tail_sse(path, offset, 200);
        if next > offset {
            offset = next;
            if write!(stream, "{body}").is_err() || stream.flush().is_err() {
                break;
            }
            idle = 0;
        } else if idle.is_multiple_of(3)
            && write!(stream, "{}", crate::panels::sse::heartbeat()).is_err()
        {
            break;
        }
        idle += 1;
        std::thread::sleep(crate::panels::sse::POLL);
    }
    Ok(())
}

/// GET /v1/trace?agent= - per-tool-call timeline as JSON.
fn serve_panels_trace(stream: &mut TcpStream, query: Option<&str>) -> Result<()> {
    let Some(agent) = panels_agent(query) else {
        return write_http(
            stream,
            "400 Bad Request",
            "application/json",
            br#"{"ok":false,"error":"agent required"}"#,
        );
    };
    let Some(cwd) = crate::panels::http::agent_cwd(&agent) else {
        return panels_404(stream);
    };
    let body = serde_json::to_string(&crate::panels::trace::trace_json(&agent, &cwd))
        .map_err(|e| anyhow!("trace: {e}"))?;
    write_http(stream, "200 OK", "application/json", body.as_bytes())
}

/// GET /v1/edits?agent= - changed files with diff stats as JSON.
fn serve_panels_edits(stream: &mut TcpStream, query: Option<&str>) -> Result<()> {
    serve_panels_trace(stream, query)
}

fn serve_websocket(
    stream: &mut TcpStream,
    headers: &std::collections::BTreeMap<String, String>,
    state: &Arc<DaemonState>,
) -> Result<()> {
    let Some(ws_key) = headers.get("sec-websocket-key") else {
        return write_http(
            stream,
            "400 Bad Request",
            "text/plain",
            b"missing Sec-WebSocket-Key",
        );
    };
    let accept = ws_accept_key(ws_key);
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    )?;
    stream.flush()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));

    let (tx, rx) = mpsc::channel();
    state.hub().add_event_sub(Vec::new(), tx.clone());
    state.hub().add_signal_sub(Vec::new(), Vec::new(), None, tx);

    let mut scratch = [0u8; 64];
    while !state.is_stopped() {
        // Detect client close frames / disconnects without blocking push delivery.
        if let Ok(0) = stream.read(&mut scratch) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(frame) => {
                let text = serde_json::to_string(&frame)?;
                if write_ws_text_frame(stream, text.as_bytes()).is_err() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if state.stopped_flag().load(Ordering::Acquire) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn write_ws_text_frame(stream: &mut TcpStream, payload: &[u8]) -> std::io::Result<()> {
    let mut header = Vec::with_capacity(10);
    header.push(0x81); // FIN + text opcode
    let len = payload.len();
    if len < 126 {
        header.push(len as u8);
    } else if len <= u16::MAX as usize {
        header.push(126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    stream.write_all(&header)?;
    stream.write_all(payload)?;
    stream.flush()
}

/// RFC 6455 Sec-WebSocket-Accept = base64(SHA1(key + WS_GUID)).
fn ws_accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1_digest(&input);
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// Minimal pure-Rust SHA-1 (RFC 3174) used solely for RFC 6455 WebSocket handshake.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (idx, h) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[idx * 4..(idx + 1) * 4].copy_from_slice(&h.to_be_bytes());
    }
    out
}

const BATTLEFIELD_HTML: &str = include_str!("battlefield.html");
const FIELD_HTML: &str = concat!(
    include_str!("field/page.html"),
    include_str!("field/iso.js"),
    "\n",
    include_str!("field/terrain.js"),
    "\n",
    include_str!("field/buildings.js"),
    "\n",
    include_str!("field/unitlogic.js"),
    "\n",
    include_str!("field/unitfeed.js"),
    "\n",
    include_str!("field/pathing.js"),
    "\n",
    include_str!("field/walkable.js"),
    "\n",
    include_str!("field/units.js"),
    "\n",
    include_str!("field/ui.js"),
    "\n",
    include_str!("field/main.js"),
    "\n",
    "</script>\n</body>\n</html>\n"
);
const TERMINALS_HTML: &str = include_str!("terminals.html");
const CANVAS_HTML: &str = include_str!("canvas.html");
const CANVAS_JS: &str = include_str!("canvas.js");
const CANVAS_MIRROR_JS: &str = include_str!("canvas_mirror.js");
const CANVAS_INTERACT_JS: &str = include_str!("canvas_interact.js");

const DASHBOARD_HTML: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>h1 Fleet Status</title>
<style>
body{background:#0b0e14;color:#e6edf3;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;margin:1.5rem}
h1{font-size:1.1rem;color:#7ee787;letter-spacing:.04em}
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(260px,1fr));gap:.8rem;margin:1rem 0}
.card{background:#161b22;border:1px solid #30363d;border-radius:8px;padding:.8rem}
.tag{display:inline-block;padding:2px 6px;border-radius:4px;font-size:.75rem;background:#21262d;color:#79c0ff}
pre{background:#161b22;border:1px solid #30363d;border-radius:8px;padding:.8rem;max-height:260px;overflow:auto;font-size:.8rem}
</style></head><body>
<h1>H1 BATTLEFIELD · LIVE PUSH STREAM</h1>
<div id="supply">loading...</div>
<div class="grid" id="units"></div>
<pre id="events"></pre>
<script>
const tok=new URLSearchParams(location.search).get('token');
const q=tok?('?token='+encodeURIComponent(tok)):'';
const hdr=tok?{'Authorization':'Bearer '+tok}:{};
async function refresh(){
  const r=await fetch('/v1/map'+q,{headers:hdr});
  if(!r.ok){document.getElementById('supply').textContent='HTTP '+r.status;return;}
  const m=await r.json();
  document.getElementById('supply').textContent=`Supply ${m.supply.used} (${m.supply.working} working · ${m.supply.asking} asking · ${m.supply.stalled} stalled · ${m.alerts.length} alerts)`;
  const all=[...m.commandCenters,...m.units];
  document.getElementById('units').innerHTML=all.map(u=>`<div class="card"><b>${u.glyph} ${u.name}</b> <span class="tag">${u.status}</span><div>${u.kind} · ${u.model||'-'}</div><div>zone: ${u.zone} · ctx: ${u.context||'-'}</div></div>`).join('');
}
refresh();
const proto=location.protocol==='https:'?'wss:':'ws:';
const ws=new WebSocket(`${proto}//${location.host}/v1/ws${q}`);
ws.onmessage=e=>{const el=document.getElementById('events');el.textContent=(e.data+'\n'+el.textContent).slice(0,8000);refresh();};
setInterval(refresh,5000);
</script></body></html>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_websocket_accept_vector_and_loopback_policy() {
        // Official RFC 6455 Section 1.3 test vector.
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert!(validate_bind("127.0.0.1:7431".parse().unwrap(), None).is_ok());
        assert!(validate_bind("0.0.0.0:7431".parse().unwrap(), None).is_err());
        assert!(validate_bind("0.0.0.0:7431".parse().unwrap(), Some("secret-tok")).is_ok());
    }

    #[test]
    fn battlefield_route_requires_auth_and_is_self_contained() {
        assert!(auth_required("/battlefield"));
        assert!(auth_required("/battlefield/classic"));
        assert!(auth_required("/v1/map"));
        assert!(!auth_required("/"));
        let headers = std::collections::BTreeMap::new();
        assert!(!check_auth(&headers, None, "secret-tok"));
        assert!(!check_auth(&headers, Some("token=wrong"), "secret-tok"));
        assert!(check_auth(&headers, Some("token=secret-tok"), "secret-tok"));
        // the classic canvas page remains the ?view=classic fallback
        let (content_type, body) = static_route("/battlefield/classic").expect("classic route");
        assert_eq!(content_type, "text/html; charset=utf-8");
        let html = std::str::from_utf8(body).expect("utf8 html");
        for needle in [
            "perlin2",
            "fbm",
            "/v1/map",
            "/v1/events",
            "prefers-reduced-motion",
            "production",
            "upgrade",
        ] {
            assert!(html.contains(needle), "missing {needle}");
        }
        for banned in ["http://", "https://", "src=", "@import"] {
            assert!(!html.contains(banned), "external ref {banned}");
        }
        // the default /battlefield route serves the new 2.5D field page
        let (content_type, body) = static_route("/battlefield").expect("field route");
        assert_eq!(content_type, "text/html; charset=utf-8");
        let html = std::str::from_utf8(body).expect("utf8 html");
        assert!(html.contains("/v1/map"), "field page fetches map");
        assert!(html.contains("isoPoint"), "field page has iso math");
        assert!(html.contains("Terrain"), "field page has terrain layer");
        for banned in ["http://", "https://", "src=", "@import"] {
            assert!(!html.contains(banned), "external ref {banned}");
        }
        assert!(static_route("/nope").is_none());
    }

    #[test]
    fn terminals_route_requires_auth_and_is_self_contained() {
        assert!(auth_required("/terminals"));
        assert!(auth_required("/v1/screen/unit-1"));
        let (content_type, body) = static_route("/terminals").expect("terminals route");
        assert_eq!(content_type, "text/html; charset=utf-8");
        let html = std::str::from_utf8(body).expect("utf8 html");
        for needle in [
            "Battlefield",
            "Terminals",
            "/v1/sessions",
            "/v1/screen/",
            "/v1/events",
            "read-only",
            "production",
            "upgrade",
        ] {
            assert!(html.contains(needle), "missing {needle}");
        }
        for banned in ["http://", "https://", "src=", "@import", "/v1/send"] {
            assert!(!html.contains(banned), "external or input ref {banned}");
        }
    }

    #[test]
    fn screen_route_decodes_name_and_unknown_session_is_none() {
        assert_eq!(
            screen_route_name("/v1/screen/unit-1").as_deref(),
            Some("unit-1")
        );
        assert_eq!(
            screen_route_name("/v1/screen/a%20b").as_deref(),
            Some("a b")
        );
        assert_eq!(screen_route_name("/v1/screen/"), None);
        assert_eq!(screen_route_name("/v1/screen/a/b"), None);
        assert_eq!(screen_route_name("/v1/screen/%zz"), None);
        let state = DaemonState::new(std::path::PathBuf::from("/tmp/h1-screen-test.sock"));
        assert!(state.screen_json("no-such-unit").is_none());
    }

    #[test]
    fn view_switch_module_is_served_and_auth_gated() {
        assert!(auth_required("/canvas_view_switch.js"));
        let (ct, body) = static_route("/canvas_view_switch.js").expect("served");
        assert_eq!(ct, "text/javascript; charset=utf-8");
        let js = String::from_utf8_lossy(body);
        assert!(js.contains("mountRts"));
        let html = String::from_utf8_lossy(CANVAS_HTML.as_bytes());
        assert!(html.contains("/canvas_view_switch.js"));
    }
}
