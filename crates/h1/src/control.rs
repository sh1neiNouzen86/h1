//! The host's control server (specs 004 and 007): per connection one JSON line in, one JSON line out.
//!
//! Operations: `send`, `screen`, `screen_ansi`, `resize` (spec 004 and attach) and, from spec 007,
//! `status`, `screen_json`, `wait` and `stop`. A client that gets "unknown operation" from an older
//! host falls back to doing the work itself with `send` and `screen`.
//!
//! Every connection has its own thread, so a `wait` that blocks for minutes never delays a `send`
//! or a `screen` from another caller.

use std::collections::VecDeque;
use std::sync::Condvar;

use base64::Engine as _;

use super::*;
use state::WaitSpec;

/// Concurrent control connections. Beyond this a caller is told to retry, which keeps a runaway
/// script from exhausting threads.
const MAX_HANDLERS: usize = 64;

/// Bounded per-session PTY output ring buffer (256 KiB) for instant re-attach replay.
const OUTPUT_RING_CAP: usize = 256 * 1024;

/// How often a blocked `wait` wakes to re-check idle deadlines when no output arrives.
const WAIT_POLL: Duration = Duration::from_millis(20);

pub(crate) struct OutputRing {
    buf: VecDeque<u8>,
    cap: usize,
}

impl OutputRing {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap.min(16 * 1024)),
            cap,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        if bytes.len() >= self.cap {
            self.buf.clear();
            self.buf
                .extend(&bytes[bytes.len().saturating_sub(self.cap)..]);
            return;
        }
        let overflow = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.buf.drain(..overflow);
        }
        self.buf.extend(bytes);
    }

    pub(crate) fn snapshot(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.buf.len());
        let (a, b) = self.buf.as_slices();
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        out
    }
}

pub(crate) struct Activity {
    pub last_output: Instant,
    pub bytes: u64,
}

pub(crate) struct HostInfo {
    pub name: Option<String>,
    pub title: Option<String>,
    pub command: Vec<String>,
    pub cwd: Option<String>,
    pub started_ms: u64,
    pub pid: u32,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub(crate) struct GuardRuntime {
    pub soft_nudges: u32,
    pub failovers: u32,
    pub last_ctx_pct: Option<f32>,
    pub active_model: Option<String>,
    pub last_breach: Option<String>,
}

pub(crate) struct HostShared {
    pub writer: SharedWriter,
    pub hub: Arc<crate::hub::Hub>,
    /// Optional daemon-wide hub so events & signals also fan out to daemon subscribers.
    pub global_hub: Option<Arc<crate::hub::Hub>>,
    pub parser: Arc<Mutex<vt100::Parser>>,
    pub ring: Mutex<OutputRing>,
    pub attach_subs: Mutex<Vec<mpsc::Sender<Vec<u8>>>>,
    pub output_notify: Arc<(Mutex<u64>, Condvar)>,
    pub guard_config: Mutex<Option<crate::wire::GuardConfig>>,
    pub guard_runtime: Mutex<GuardRuntime>,
    pub resizer: Resizer,
    pub recorder: Option<Arc<Mutex<Recorder>>>,
    pub stopped: Arc<AtomicBool>,
    pub activity: Mutex<Activity>,
    pub exit_code: Mutex<Option<i32>>,
    pub killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    pub child_pid: Option<u32>,
    pub daemon_managed: bool,
    pub info: HostInfo,
    pub started: Instant,
    pub handlers: AtomicUsize,
    /// Present only for labs opened with `--auto-rearm` and a name.
    pub watch: Option<InputWatch>,
}

/// Watches what is typed into a hosted program (`h1 open --auto-rearm`) and reports when a submitted
/// line is exactly the new-session command. Text that merely contains the command does not match; the
/// line buffer follows backspace and kill-line, and ignores escape sequences (arrows, bracketed paste).
pub(crate) struct InputWatch {
    new_cmd: String,
    line: Mutex<Vec<u8>>,
    busy: AtomicBool,
}

impl InputWatch {
    pub fn new(new_cmd: &str) -> Self {
        InputWatch {
            new_cmd: new_cmd.trim().to_owned(),
            line: Mutex::new(Vec::new()),
            busy: AtomicBool::new(false),
        }
    }

    /// Feeds typed bytes. True when a submitted line equals the command and no re-arm is already running.
    pub fn feed(&self, data: &[u8]) -> bool {
        let mut line = self.line.lock().unwrap();
        let mut hit = false;
        let mut i = 0;
        while i < data.len() {
            match data[i] {
                0x1b => {
                    i += 1;
                    if data.get(i) == Some(&b'[') {
                        i += 1;
                        while i < data.len() && !(0x40..=0x7e).contains(&data[i]) {
                            i += 1;
                        }
                    }
                }
                b'\r' | b'\n' => {
                    if !line.is_empty() && line.as_slice() == self.new_cmd.as_bytes() {
                        hit = true;
                    }
                    line.clear();
                }
                0x7f | 0x08 => {
                    line.pop();
                }
                0x03 | 0x15 => line.clear(),
                0x20..=0x7e | 0x80..=0xff => line.push(data[i]),
                _ => {}
            }
            i += 1;
        }
        hit && !self.busy.swap(true, Ordering::SeqCst)
    }

    pub fn done(&self) {
        self.busy.store(false, Ordering::SeqCst);
    }
}

/// Called with every chunk written into the hosted program by a person or by `h1 send`.
pub(crate) fn watch_input(shared: &Arc<HostShared>, data: &[u8]) {
    let Some(watch) = &shared.watch else { return };
    if !watch.feed(data) {
        return;
    }
    let Some(name) = shared.info.name.clone() else {
        watch.done();
        return;
    };
    let shared = shared.clone();
    std::thread::spawn(move || {
        let _ = crate::commands::auto_rearm(&name);
        if let Some(watch) = &shared.watch {
            watch.done();
        }
    });
}

impl HostShared {
    pub(crate) fn new_ring() -> Mutex<OutputRing> {
        Mutex::new(OutputRing::new(OUTPUT_RING_CAP))
    }

    /// Called for every chunk the hosted program writes.
    pub fn note_output(&self, bytes: &[u8]) {
        {
            let mut activity = self.activity.lock().unwrap();
            activity.last_output = Instant::now();
            activity.bytes += bytes.len() as u64;
        }
        self.ring.lock().unwrap().push(bytes);
        {
            let mut subs = self.attach_subs.lock().unwrap();
            if !subs.is_empty() {
                let chunk = bytes.to_vec();
                subs.retain(|tx| tx.send(chunk.clone()).is_ok());
            }
        }
        let (lock, cvar) = &*self.output_notify;
        let mut seq = lock.lock().unwrap();
        *seq = seq.wrapping_add(1);
        cvar.notify_all();
    }

    /// Wake any waiters/observers on exit or stop.
    pub fn notify_state_change(&self) {
        let (lock, cvar) = &*self.output_notify;
        let mut seq = lock.lock().unwrap();
        *seq = seq.wrapping_add(1);
        cvar.notify_all();
    }

    pub(crate) fn quiet_ms(&self) -> u64 {
        self.activity
            .lock()
            .unwrap()
            .last_output
            .elapsed()
            .as_millis() as u64
    }

    pub(crate) fn exit_code(&self) -> Option<i32> {
        *self.exit_code.lock().unwrap()
    }

    pub(crate) fn emit_event(
        &self,
        app: &str,
        kind: crate::wire::EventKind,
        detail: Option<Value>,
    ) {
        let ev = self.hub.emit_event(app, kind, detail);
        if let Some(global) = &self.global_hub {
            global.fanout_event(ev);
        }
    }
}

/// Returns true when `pid` is no longer a live process (missing, or Linux zombie `Z`).
pub(crate) fn process_is_dead(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        match std::fs::read_to_string(&stat_path) {
            Ok(stat) => {
                // Format: `pid (comm) state ...`; find the last `)` to skip spaces in comm.
                if let Some(after) = stat.rsplit_once(')').map(|(_, r)| r.trim_start())
                    && let Some(state) = after.chars().next()
                    && matches!(state, 'Z' | 'X' | 'x')
                {
                    return true;
                }
                false
            }
            Err(_) => true,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
    #[cfg(windows)]
    {
        // Best-effort check via tasklist; if not found, treat as dead.
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|out| !String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
            .unwrap_or(true)
    }
}

/// Send signal to a process group (and direct PID) on Unix.
#[cfg(unix)]
pub(crate) fn signal_process_group(pid: u32, sig: i32) {
    if pid == 0 {
        return;
    }
    let pid_t = pid as libc::pid_t;
    unsafe {
        let pgid = libc::getpgid(pid_t);
        if pgid > 1 && pgid != libc::getpgrp() {
            let _ = libc::kill(-pgid, sig);
        }
        let _ = libc::kill(pid_t, sig);
    }
}

/// Kill process tree for a PID on Windows.
#[cfg(windows)]
pub(crate) fn kill_pid_tree_force(pid: u32) {
    if pid == 0 {
        return;
    }
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output();
}

fn ok() -> Value {
    json!({ "ok": true })
}

fn failure(message: impl Into<String>) -> Value {
    json!({ "ok": false, "error": message.into() })
}

pub(crate) fn serve_socket(listener: ipc::Listener, shared: Arc<HostShared>) {
    while !shared.stopped.load(Ordering::Acquire) {
        match ipc::accept(&listener) {
            Ok(stream) => {
                if shared.handlers.fetch_add(1, Ordering::AcqRel) >= MAX_HANDLERS {
                    shared.handlers.fetch_sub(1, Ordering::AcqRel);
                    let _ = reply(&stream, &failure("too many control connections; retry"));
                    continue;
                }
                let shared = shared.clone();
                thread::spawn(move || {
                    let _ = handle_control(stream, &shared);
                    shared.handlers.fetch_sub(1, Ordering::AcqRel);
                });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
}

fn reply(stream: &ipc::Stream, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    let mut stream = stream;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

fn handle_control(stream: ipc::Stream, shared: &Arc<HostShared>) -> Result<()> {
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let value: Value = match serde_json::from_str(&line) {
        Ok(value) => value,
        Err(error) => return reply(&stream, &failure(format!("invalid request: {error}"))),
    };
    handle_control_value(stream, shared, value)
}

pub(crate) fn handle_control_value(
    stream: ipc::Stream,
    shared: &Arc<HostShared>,
    value: Value,
) -> Result<()> {
    let op = value
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if op == "attach_stream" {
        return handle_attach_stream(stream, shared);
    }
    // Wire ops (signals/events/relations) are tried through `wire::Request` before
    // `dispatch` answers "unknown operation" (see the wire contract header).
    if matches!(
        op.as_str(),
        "signal_emit"
            | "signal_listen"
            | "event_subscribe"
            | "guard_set"
            | "guard_get"
            | "relation_add"
            | "relation_remove"
            | "relation_list"
            | "relation_release"
    ) {
        let request: crate::wire::Request = match serde_json::from_value(value) {
            Ok(request) => request,
            Err(error) => {
                return reply(&stream, &failure(format!("invalid request: {error}")));
            }
        };
        return handle_wire(stream, shared, request);
    }
    reply(&stream, &dispatch(&value, shared))
}

/// Push-based attach stream: replays the current formatted screen immediately, then streams every
/// raw PTY output chunk in base64 as it arrives (zero polling, instant re-attach).
fn handle_attach_stream(stream: ipc::Stream, shared: &Arc<HostShared>) -> Result<()> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    shared.attach_subs.lock().unwrap().push(tx);
    let replay_ansi = op_screen_ansi(shared)
        .get("screen")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .as_bytes()
        .to_vec();
    let replay_b64 = base64::engine::general_purpose::STANDARD.encode(&replay_ansi);
    reply(
        &stream,
        &json!({ "ok": true, "stream": true, "replay_b64": replay_b64 }),
    )?;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                let data_b64 = base64::engine::general_purpose::STANDARD.encode(&chunk);
                let frame = json!({ "frame": "output", "data_b64": data_b64 });
                if reply(&stream, &frame).is_err() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if shared.stopped.load(Ordering::Acquire) || shared.exit_code().is_some() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = reply(&stream, &json!({ "frame": "end" }));
    Ok(())
}

pub(crate) fn response_value(response: crate::wire::Response) -> Value {
    serde_json::to_value(response)
        .unwrap_or_else(|_| json!({ "ok": false, "error": "failed to serialize response" }))
}

fn write_frame(stream: &ipc::Stream, frame: &crate::wire::Frame) -> Result<()> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    let mut stream = stream;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

fn handle_wire(
    stream: ipc::Stream,
    shared: &Arc<HostShared>,
    request: crate::wire::Request,
) -> Result<()> {
    use crate::wire::{Frame, Request, Response};
    match request {
        Request::SignalEmit { signal } => {
            if !crate::hub::valid_signal_name(&signal.name) {
                return reply(
                    &stream,
                    &response_value(Response::Plain {
                        ok: false,
                        error: Some(format!("invalid signal name: {}", signal.name)),
                    }),
                );
            }
            let mut signal = signal;
            // The receiving host stamps the envelope: target, time and per-host seq.
            signal.to = shared.info.name.clone();
            signal.ts_ms = crate::hub::now_ms();
            signal.seq = shared.hub.next_seq();
            let mut delivered = shared.hub.deliver_signal(&signal);
            if let Some(global) = &shared.global_hub {
                delivered += global.deliver_signal(&signal);
            }
            // Optional direct PTY delivery so agent recipients wake up immediately.
            if signal.inject_pty {
                let from = signal.from.as_deref().unwrap_or("h1");
                let corr = signal
                    .corr
                    .as_deref()
                    .map(|c| format!(" corr={c}"))
                    .unwrap_or_default();
                let payload = match &signal.data {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                let line = if payload.is_empty() {
                    format!("[h1 signal from={from} name={}{corr}]\r", signal.name)
                } else {
                    format!(
                        "[h1 signal from={from} name={}{corr}] {payload}\r",
                        signal.name
                    )
                };
                if let Ok(mut w) = shared.writer.lock() {
                    let _ = w.write_all(line.as_bytes());
                    let _ = w.flush();
                }
            }
            reply(
                &stream,
                &response_value(Response::Delivered {
                    ok: true,
                    delivered,
                }),
            )
        }
        Request::SignalListen { names, types, corr } => handle_stream(
            stream,
            shared,
            move |hub, tx| hub.add_signal_sub(names, types, corr, tx),
            None,
        ),
        Request::GuardSet { config } => {
            *shared.guard_config.lock().unwrap() = Some(config.clone());
            shared.notify_state_change();
            reply(&stream, &json!({ "ok": true, "config": config }))
        }
        Request::GuardGet => {
            let config = shared.guard_config.lock().unwrap().clone();
            let runtime = shared.guard_runtime.lock().unwrap().clone();
            reply(
                &stream,
                &json!({ "ok": true, "config": config, "runtime": runtime }),
            )
        }
        Request::EventSubscribe { kinds, replay } => {
            let replay_frame = if replay {
                shared
                    .hub
                    .last_event()
                    .filter(|event| kinds.is_empty() || kinds.contains(&event.kind))
                    .map(Frame::Event)
            } else {
                None
            };
            handle_stream(
                stream,
                shared,
                move |hub, tx| hub.add_event_sub(kinds, tx),
                replay_frame,
            )
        }
        other => reply(&stream, &crate::observe::relation_op(shared, other)),
    }
}

/// Serve one streaming subscription: register the caller's sender with the hub,
/// answer `{"ok":true,"stream":true}`, then write one `Frame` per line until the
/// client disconnects or the host goes away (then a final `end` frame).
fn handle_stream(
    stream: ipc::Stream,
    shared: &Arc<HostShared>,
    register: impl FnOnce(&crate::hub::Hub, mpsc::Sender<crate::wire::Frame>),
    replay: Option<crate::wire::Frame>,
) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    register(&shared.hub, tx);
    reply(&stream, &json!({ "ok": true, "stream": true }))?;
    if let Some(frame) = &replay {
        write_frame(&stream, frame)?;
    }
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(frame) => {
                if write_frame(&stream, &frame).is_err() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if shared.stopped.load(Ordering::Acquire) || shared.hub.is_closed() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = write_frame(&stream, &crate::wire::Frame::End);
    Ok(())
}

fn dispatch(request: &Value, shared: &Arc<HostShared>) -> Value {
    let op = request
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match op {
        "send" => op_send(request, shared),
        "screen" => {
            let text = shared.parser.lock().unwrap().screen().contents();
            json!({ "ok": true, "screen": text })
        }
        "screen_ansi" => op_screen_ansi(shared),
        "screen_json" => op_screen_json(request, shared),
        "ring" => op_ring(shared),
        "resize" => op_resize(request, shared),
        "status" => op_status(shared),
        "wait" => op_wait(request, shared),
        "stop" => op_stop(request, shared),
        other => failure(format!("unknown operation: {other}")),
    }
}

fn op_send(request: &Value, shared: &Arc<HostShared>) -> Value {
    let data: Vec<u8> = match request.get("data").cloned().map(serde_json::from_value) {
        Some(Ok(data)) => data,
        Some(Err(error)) => return failure(format!("invalid request: {error}")),
        None => Vec::new(),
    };
    let result = (|| -> Result<()> {
        let mut output = shared.writer.lock().unwrap();
        output.write_all(&data)?;
        output.flush()?;
        if let Some(recorder) = &shared.recorder {
            recorder.lock().unwrap().chunk("input", &data)?;
        }
        Ok(())
    })();
    if result.is_ok() && request.get("watch").and_then(Value::as_bool) != Some(false) {
        watch_input(shared, &data);
    }
    match result {
        Ok(()) => ok(),
        Err(error) => failure(error.to_string()),
    }
}

fn op_screen_ansi(shared: &HostShared) -> Value {
    let parser = shared.parser.lock().unwrap();
    let screen = parser.screen();
    let mut bytes = screen.contents_formatted();
    let (row, col) = screen.cursor_position();
    bytes.extend(format!("\x1b[{};{}H", row + 1, col + 1).bytes());
    bytes.extend(if screen.hide_cursor() {
        &b"\x1b[?25l"[..]
    } else {
        &b"\x1b[?25h"[..]
    });
    json!({ "ok": true, "screen": String::from_utf8_lossy(&bytes).into_owned() })
}

fn op_resize(request: &Value, shared: &HostShared) -> Value {
    let rows = request.get("rows").and_then(Value::as_u64).unwrap_or(0) as u16;
    let cols = request.get("cols").and_then(Value::as_u64).unwrap_or(0) as u16;
    if rows == 0 || cols == 0 {
        return failure("resize needs rows and cols greater than zero");
    }
    let size = PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    };
    let result = match shared.resizer.upgrade() {
        Some(master) => master
            .lock()
            .unwrap()
            .resize(size)
            .map_err(|error| error.to_string()),
        None => Err("the child has exited".to_string()),
    };
    match result {
        Ok(()) => {
            shared.parser.lock().unwrap().set_size(rows, cols);
            ok()
        }
        Err(error) => failure(error),
    }
}

fn color(color: vt100::Color) -> Value {
    match color {
        vt100::Color::Default => json!("default"),
        vt100::Color::Idx(index) => json!(index),
        vt100::Color::Rgb(red, green, blue) => json!(format!("#{red:02x}{green:02x}{blue:02x}")),
    }
}

/// Runs of cells that are not in the default style, per row. The text of a run is what is shown
/// there, so a caller can find, for example, the grey suggestion after a prompt.
fn styled_runs(screen: &vt100::Screen) -> Vec<Value> {
    type Style = (vt100::Color, vt100::Color, bool, bool, bool, bool);
    let (rows, cols) = screen.size();
    let mut runs = Vec::new();
    for row in 0..rows {
        let mut current: Option<(u16, Style, String)> = None;
        let mut flush = |run: Option<(u16, Style, String)>, end: u16| {
            if let Some((start, style, text)) = run
                && !text.trim().is_empty()
            {
                runs.push(json!({
                    "row": row, "col": start, "len": end - start, "text": text,
                    "fg": color(style.0), "bg": color(style.1),
                    "bold": style.2, "italic": style.3, "underline": style.4, "inverse": style.5,
                }));
            }
        };
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let style: Style = (
                cell.fgcolor(),
                cell.bgcolor(),
                cell.bold(),
                cell.italic(),
                cell.underline(),
                cell.inverse(),
            );
            let plain = style
                == (
                    vt100::Color::Default,
                    vt100::Color::Default,
                    false,
                    false,
                    false,
                    false,
                );
            let text = if cell.has_contents() {
                cell.contents()
            } else {
                " ".to_string()
            };
            match &mut current {
                Some((_, run_style, run_text)) if !plain && *run_style == style => {
                    run_text.push_str(&text)
                }
                _ => {
                    flush(current.take(), col);
                    if !plain {
                        current = Some((col, style, text));
                    }
                }
            }
        }
        flush(current.take(), cols);
    }
    runs
}

/// Rendered screen with styled spans, for read-only web mirrors. No input path.
pub(crate) fn screen_json(shared: &HostShared) -> Value {
    op_screen_json(&json!({ "spans": true }), shared)
}

fn op_screen_json(request: &Value, shared: &HostShared) -> Value {
    let parser = shared.parser.lock().unwrap();
    let screen = parser.screen();
    let (rows, cols) = screen.size();
    let (cursor_row, cursor_col) = screen.cursor_position();
    let lines: Vec<String> = screen.rows(0, cols).collect();
    let mut value = json!({
        "ok": true, "rows": rows, "cols": cols, "cursor": [cursor_row, cursor_col],
        "hide_cursor": screen.hide_cursor(), "application_cursor": screen.application_cursor(),
        "alternate_screen": screen.alternate_screen(), "title": screen.title(), "lines": lines,
    });
    if request
        .get("spans")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        value["spans"] = Value::Array(styled_runs(screen));
    }
    value
}

fn op_ring(shared: &HostShared) -> Value {
    let bytes = shared.ring.lock().unwrap().snapshot();
    let data_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    json!({
        "ok": true,
        "bytes": bytes.len(),
        "data_b64": data_b64,
        "text": String::from_utf8_lossy(&bytes),
    })
}

fn op_status(shared: &HostShared) -> Value {
    let (rows, cols, cursor, hide, application, bracketed_paste, title, ctx_pct) = {
        let parser = shared.parser.lock().unwrap();
        let screen = parser.screen();
        let (rows, cols) = screen.size();
        let (row, col) = screen.cursor_position();
        let contents = screen.contents();
        (
            rows,
            cols,
            [row, col],
            screen.hide_cursor(),
            screen.application_cursor(),
            screen.bracketed_paste(),
            screen.title().to_owned(),
            state::extract_ctx_pct(&contents),
        )
    };
    let (quiet_ms, bytes) = {
        let activity = shared.activity.lock().unwrap();
        (
            activity.last_output.elapsed().as_millis() as u64,
            activity.bytes,
        )
    };
    let exit_code = shared.exit_code();
    json!({
        "ok": true, "version": env!("CARGO_PKG_VERSION"), "pid": shared.info.pid, "child_pid": shared.child_pid,
        "daemon": shared.daemon_managed, "name": shared.info.name,
        "title": shared.info.title, "command": shared.info.command, "cwd": shared.info.cwd,
        "started_ms": shared.info.started_ms, "uptime_ms": shared.started.elapsed().as_millis() as u64,
        "rows": rows, "cols": cols, "cursor": cursor, "hide_cursor": hide, "application_cursor": application,
        "bracketed_paste": bracketed_paste, "ctx_pct": ctx_pct,
        "window_title": title, "quiet_ms": quiet_ms, "bytes_out": bytes,
        "running": exit_code.is_none(), "exit_code": exit_code,
    })
}

/// Blocks until the conditions of `spec` hold, the program exits, or `timeout_ms` passes.
/// Wakes immediately on PTY output via `output_notify` condvar.
fn op_wait(request: &Value, shared: &Arc<HostShared>) -> Value {
    let spec: WaitSpec = match request.get("spec").cloned().map(serde_json::from_value) {
        Some(Ok(spec)) => spec,
        Some(Err(error)) => return failure(format!("invalid wait: {error}")),
        None => WaitSpec::default(),
    };
    let compiled = match spec.compile() {
        Ok(compiled) => compiled,
        Err(error) => return failure(format!("{error:#}")),
    };
    let timeout = Duration::from_millis(
        request
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(120_000),
    );
    let min_wait = Duration::from_millis(
        request
            .get("min_wait_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    );
    let begun = Instant::now();
    let (lock, cvar) = &*shared.output_notify;
    let mut seq = *lock.lock().unwrap();
    loop {
        let screen = shared.parser.lock().unwrap().screen().contents();
        let elapsed = begun.elapsed();
        if elapsed >= min_wait && compiled.met(&screen, shared.quiet_ms()) {
            return json!({ "ok": true, "met": true, "screen": screen });
        }
        if let Some(code) = shared.exit_code() {
            return json!({ "ok": true, "met": false, "exited": true, "exit_code": code, "screen": screen });
        }
        if elapsed >= timeout {
            return json!({ "ok": true, "met": false, "timed_out": true, "screen": screen });
        }
        let guard = lock.lock().unwrap();
        if *guard == seq {
            let (guard, _) = cvar.wait_timeout(guard, WAIT_POLL).unwrap();
            seq = *guard;
        } else {
            seq = *guard;
        }
    }
}

/// Zero-orphan process-group teardown: graceful interrupt/SIGTERM (unless `force`),
/// escalating cleanly to process-group `SIGKILL` (`taskkill /T /F` on Windows) and verifying exit.
pub(crate) fn terminate_session(shared: &Arc<HostShared>, force: bool, grace_ms: u64) -> Value {
    if shared.exit_code().is_some() {
        return json!({ "ok": true, "forced": force, "child_pid": shared.child_pid });
    }
    #[cfg(unix)]
    {
        if !force {
            // Send Ctrl-C to PTY + SIGTERM to child process group.
            if let Ok(mut w) = shared.writer.lock() {
                let _ = w.write_all(&[0x03]);
                let _ = w.flush();
            }
            if let Some(pid) = shared.child_pid {
                signal_process_group(pid, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(grace_ms.min(5000));
            while Instant::now() < deadline {
                if shared.exit_code().is_some() || shared.child_pid.is_some_and(process_is_dead) {
                    return json!({ "ok": true, "forced": false, "child_pid": shared.child_pid });
                }
                thread::sleep(Duration::from_millis(15));
            }
        }
        // Escalate to SIGKILL on entire process group + child killer.
        if let Some(pid) = shared.child_pid {
            signal_process_group(pid, libc::SIGKILL);
        }
        let _ = shared.killer.lock().unwrap().kill();
        let kill_deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < kill_deadline {
            if shared.exit_code().is_some() || shared.child_pid.is_some_and(process_is_dead) {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        json!({ "ok": true, "forced": true, "child_pid": shared.child_pid })
    }
    #[cfg(windows)]
    {
        if !force {
            if let Ok(mut w) = shared.writer.lock() {
                let _ = w.write_all(&[0x03]);
                let _ = w.flush();
            }
            let deadline = Instant::now() + Duration::from_millis(grace_ms.min(2000));
            while Instant::now() < deadline {
                if shared.exit_code().is_some() {
                    return json!({ "ok": true, "forced": false, "child_pid": shared.child_pid });
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = shared.killer.lock().unwrap().kill();
        if let Some(pid) = shared.child_pid {
            kill_pid_tree_force(pid);
        }
        json!({ "ok": true, "forced": true, "child_pid": shared.child_pid })
    }
}

fn op_stop(request: &Value, shared: &Arc<HostShared>) -> Value {
    let force = request
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let grace_ms = request
        .get("grace_ms")
        .and_then(Value::as_u64)
        .unwrap_or(600);
    terminate_session(shared, force, grace_ms)
}
