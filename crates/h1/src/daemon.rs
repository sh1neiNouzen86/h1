//! Persistent per-node `h1 daemon`: one long-lived process owning hosted PTYs,
//! bounded output ring buffers, incremental state observers, and the node-wide
//! push event/signal hub.
//!
//! Each hosted session ALSO exposes its per-session socket (`<session_dir>/<name>.sock`, 0600)
//! inside the daemon process so every existing CLI command (`send`, `screen`, `attach`,
//! `status`, `wait`, `stop`, `signal`, `event`, `relation`) works transparently with zero
//! breaking changes while benefiting from single-daemon persistence and instant re-attach.

use std::collections::BTreeMap;
use std::sync::Condvar;

use serde::{Deserialize, Serialize};

use super::*;

#[derive(Debug, Args)]
pub(crate) struct DaemonArgs {
    #[command(subcommand)]
    pub action: DaemonAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum DaemonAction {
    /// Run the per-node daemon in the foreground (used by systemd/scheduled-task or `daemon start`).
    Run(DaemonRunArgs),
    /// Start the per-node daemon in the background if not already running.
    Start(DaemonStartArgs),
    /// Stop the running per-node daemon and all sessions it hosts.
    Stop(DaemonStopArgs),
    /// Show whether the per-node daemon is running, its socket, pid, uptime, and hosted sessions.
    Status(DaemonStatusArgs),
    /// Install (or print) a systemd --user service (Linux) or Scheduled Task (Windows) for the daemon.
    Install(DaemonInstallArgs),
}

#[derive(Debug, Args)]
pub(crate) struct DaemonRunArgs {
    /// Override daemon socket path (defaults to `<session_dir>/daemon.sock`).
    #[arg(long, short = 's', value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Optional loopback HTTP+WebSocket status endpoint (e.g. `127.0.0.1:7431` for Gatehouse).
    #[arg(long, value_name = "IP:PORT")]
    pub http: Option<String>,
    /// Environment variable holding the bearer token for the HTTP/WebSocket endpoint.
    #[arg(long = "token-env", value_name = "ENV_VAR")]
    pub token_env: Option<String>,
    /// Optional `.bp` battleplan overlaid onto `/v1/map` (falls back to `$H1_PLAN`).
    #[arg(long, value_name = "FILE.bp")]
    pub plan: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(crate) struct DaemonStartArgs {
    /// Seconds to wait for the daemon socket to answer.
    #[arg(long, short = 't', default_value_t = 10)]
    pub timeout: u64,
    /// Optional loopback HTTP+WebSocket status endpoint (e.g. `127.0.0.1:7431`).
    #[arg(long, value_name = "IP:PORT")]
    pub http: Option<String>,
    /// Environment variable holding the bearer token for the HTTP/WebSocket endpoint.
    #[arg(long = "token-env", value_name = "ENV_VAR")]
    pub token_env: Option<String>,
    /// Optional `.bp` battleplan overlaid onto `/v1/map` (falls back to `$H1_PLAN`).
    #[arg(long, value_name = "FILE.bp")]
    pub plan: Option<PathBuf>,
    /// Print JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct DaemonStopArgs {
    /// Force-kill all hosted sessions immediately.
    #[arg(long, short = 'f')]
    pub force: bool,
    /// Seconds to wait for daemon shutdown.
    #[arg(long, short = 't', default_value_t = 5)]
    pub timeout: u64,
}

#[derive(Debug, Args)]
pub(crate) struct DaemonStatusArgs {
    /// Print JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct DaemonInstallArgs {
    /// Print the service definition / install command without writing files or invoking systemctl.
    #[arg(long)]
    pub print_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OpenSessionRequest {
    pub name: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub record: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub brief: Option<String>,
    #[serde(default)]
    pub resume_log: Option<String>,
    #[serde(default)]
    pub new_cmd: Option<String>,
    #[serde(default)]
    pub ready_regex: Option<String>,
    #[serde(default)]
    pub auto_rearm: bool,
    #[serde(default)]
    pub guard: Option<crate::wire::GuardConfig>,
}

fn default_cols() -> u16 {
    150
}

fn default_rows() -> u16 {
    40
}

struct ManagedSession {
    shared: Arc<control::HostShared>,
    socket: PathBuf,
    entry: session::Entry,
}

pub(crate) struct DaemonState {
    socket: PathBuf,
    started: Instant,
    started_ms: u64,
    stopped: Arc<AtomicBool>,
    hub: Arc<crate::hub::Hub>,
    sessions: Mutex<BTreeMap<String, Arc<ManagedSession>>>,
    /// Per-session lifecycle event stores (see crate::track). Wrapper/hook events
    /// fold into the authoritative state; sessions without events stay inferred.
    trackers: Arc<Mutex<BTreeMap<String, crate::track::Track>>>,
}

impl DaemonState {
    pub(crate) fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            started: Instant::now(),
            started_ms: now_ms() as u64,
            stopped: Arc::new(AtomicBool::new(false)),
            hub: Arc::new(crate::hub::Hub::new()),
            sessions: Mutex::new(BTreeMap::new()),
            trackers: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    fn push_lifecycle(&self, name: &str, event: crate::fold::LifecycleEvent) {
        self.trackers
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_default()
            .push(event);
    }

    fn session(&self, name: &str) -> Option<Arc<ManagedSession>> {
        self.sessions.lock().unwrap().get(name).cloned()
    }

    fn session_names(&self) -> Vec<String> {
        self.sessions.lock().unwrap().keys().cloned().collect()
    }

    fn total_subscribers(&self) -> usize {
        let mut total = self.hub.subscriber_count();
        for sess in self.sessions.lock().unwrap().values() {
            total += sess.shared.hub.subscriber_count();
        }
        total
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(crate) fn stopped_flag(&self) -> &Arc<AtomicBool> {
        &self.stopped
    }

    pub(crate) fn hub(&self) -> &Arc<crate::hub::Hub> {
        &self.hub
    }

    pub(crate) fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    pub(crate) fn sessions_json(&self) -> Value {
        let list: Vec<Value> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(|managed| {
                let screen = managed.shared.parser.lock().unwrap().screen().contents();
                let quiet_ms = managed.shared.quiet_ms();
                let st = if managed.shared.exit_code().is_some() {
                    "gone"
                } else {
                    state::classify(&screen, quiet_ms, 8000).name()
                };
                let mut val = serde_json::to_value(&managed.entry).unwrap_or(Value::Null);
                val["state"] = json!(st);
                val["quiet_ms"] = json!(quiet_ms);
                val["ctx_pct"] = json!(state::extract_ctx_pct(&screen));
                val["uptime_ms"] = json!(managed.shared.started.elapsed().as_millis() as u64);
                val
            })
            .collect();
        json!({ "ok": true, "sessions": list })
    }

    /// Live rendered screen for one session, or None when no such session runs.
    pub(crate) fn screen_json(&self, name: &str) -> Option<Value> {
        self.session(name)
            .map(|managed| control::screen_json(&managed.shared))
    }
}

pub(crate) fn run(args: DaemonArgs) -> Result<i32> {
    match args.action {
        DaemonAction::Run(a) => run_foreground(a),
        DaemonAction::Start(a) => start_background(a),
        DaemonAction::Stop(a) => stop_daemon(a),
        DaemonAction::Status(a) => status_daemon(a),
        DaemonAction::Install(a) => install_daemon(a),
    }
}

/// Returns true when the local per-node daemon answers `daemon_ping` quickly.
pub(crate) fn is_running() -> bool {
    let sock = session::daemon_socket();
    commands::request_with_timeout(
        &sock,
        json!({ "op": "daemon_ping" }),
        Duration::from_millis(400),
    )
    .is_ok()
}

/// Delegate session opening to the running local daemon.
pub(crate) fn open_session_via_daemon(req: &OpenSessionRequest) -> Result<Value> {
    let sock = session::daemon_socket();
    let mut payload = serde_json::to_value(req)?;
    if let Value::Object(ref mut map) = payload {
        map.insert("op".into(), json!("session_open"));
    }
    request(&sock, payload)
}

fn reply(stream: &ipc::Stream, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    let mut s = stream;
    s.write_all(&bytes)?;
    s.flush()?;
    Ok(())
}

fn run_foreground(args: DaemonRunArgs) -> Result<i32> {
    let socket = args.socket.unwrap_or_else(session::daemon_socket);
    prepare_socket_parent(&socket)?;
    if commands::request_with_timeout(
        &socket,
        json!({ "op": "daemon_ping" }),
        Duration::from_millis(300),
    )
    .is_ok()
    {
        return Err(anyhow!(
            "h1 daemon is already running on {}",
            socket.display()
        ));
    }
    // Remove stale socket file if nothing answered ping above.
    let _ = fs::remove_file(&socket);
    let listener = ipc::bind(&socket)?;
    let pid_file = session::daemon_pid_file();
    let _ = fs::write(&pid_file, format!("{}\n", std::process::id()));

    let state = Arc::new(DaemonState::new(socket.clone()));
    if let Some(http_addr) = &args.http {
        let token = match &args.token_env {
            Some(var) => Some(
                env::var(var)
                    .with_context(|| format!("--token-env {var:?} is not set in environment"))?,
            ),
            None => None,
        };
        let overlay = crate::plan_overlay::PlanOverlay::from_path(
            crate::plan_overlay::resolve_plan_path(args.plan.as_deref()),
        )?;
        let _bound = crate::web::start(http_addr, token, state.clone(), overlay)?;
    }
    while !state.stopped.load(Ordering::Acquire) {
        match ipc::accept(&listener) {
            Ok(stream) => {
                let state = state.clone();
                thread::spawn(move || {
                    let _ = handle_daemon_conn(stream, &state);
                });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }

    // Shutdown: cleanly terminate every remaining hosted session.
    let remaining: Vec<Arc<ManagedSession>> =
        state.sessions.lock().unwrap().values().cloned().collect();
    for sess in remaining {
        let _ = control::terminate_session(&sess.shared, true, 300);
        sess.shared.stopped.store(true, Ordering::Release);
        sess.shared.notify_state_change();
        sess.shared.hub.close();
        let _ = fs::remove_file(&sess.socket);
        session::forget(&sess.entry.name);
    }
    state.hub.close();
    drop(listener);
    let _ = fs::remove_file(&socket);
    let _ = fs::remove_file(&pid_file);
    Ok(0)
}

fn handle_daemon_conn(stream: ipc::Stream, state: &Arc<DaemonState>) -> Result<()> {
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let value: Value = match serde_json::from_str(&line) {
        Ok(v) => v,
        Err(e) => {
            return reply(
                &stream,
                &json!({ "ok": false, "error": format!("invalid request: {e}") }),
            );
        }
    };
    let op = value
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    // Direct session routing on daemon.sock when `"session": "<name>"` is supplied.
    if let Some(session_name) = value.get("session").and_then(Value::as_str)
        && !matches!(
            op.as_str(),
            "session_open"
                | "session_stop"
                | "session_events"
                | "daemon_ping"
                | "daemon_status"
                | "daemon_shutdown"
        )
    {
        return match state.session(session_name) {
            Some(managed) => control::handle_control_value(stream, &managed.shared, value),
            None => reply(
                &stream,
                &json!({ "ok": false, "error": format!("no hosted session named {session_name:?}") }),
            ),
        };
    }

    match op.as_str() {
        "daemon_ping" => reply(
            &stream,
            &json!({
                "ok": true,
                "pid": std::process::id(),
                "uptime_ms": state.started.elapsed().as_millis() as u64,
                "sessions": state.sessions.lock().unwrap().len(),
            }),
        ),
        "daemon_status" => {
            let sessions = state.session_names();
            #[cfg(unix)]
            let socket_mode = {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(&state.socket)
                    .ok()
                    .map(|m| format!("{:04o}", m.permissions().mode() & 0o777))
            };
            #[cfg(not(unix))]
            let socket_mode: Option<String> = None;
            reply(
                &stream,
                &json!({
                    "ok": true,
                    "version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                    "socket": state.socket.display().to_string(),
                    "socket_mode": socket_mode,
                    "started_ms": state.started_ms,
                    "uptime_ms": state.started.elapsed().as_millis() as u64,
                    "session_count": sessions.len(),
                    "sessions": sessions,
                    "subscribers": state.total_subscribers(),
                }),
            )
        }
        "daemon_shutdown" => {
            let force = value.get("force").and_then(Value::as_bool).unwrap_or(false);
            let sessions: Vec<Arc<ManagedSession>> =
                state.sessions.lock().unwrap().values().cloned().collect();
            for sess in sessions {
                let _ = control::terminate_session(&sess.shared, force, 500);
                sess.shared.stopped.store(true, Ordering::Release);
                sess.shared.notify_state_change();
                sess.shared.hub.close();
                let _ = fs::remove_file(&sess.socket);
                session::forget(&sess.entry.name);
            }
            state.sessions.lock().unwrap().clear();
            state.stopped.store(true, Ordering::Release);
            reply(&stream, &json!({ "ok": true, "stopping": true }))
        }
        "session_open" => {
            let req: OpenSessionRequest = match serde_json::from_value(value) {
                Ok(r) => r,
                Err(e) => {
                    return reply(
                        &stream,
                        &json!({ "ok": false, "error": format!("invalid session_open: {e}") }),
                    );
                }
            };
            match open_in_daemon(state, req) {
                Ok(resp) => reply(&stream, &resp),
                Err(e) => reply(&stream, &json!({ "ok": false, "error": format!("{e:#}") })),
            }
        }
        "session_stop" => {
            let name = value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let force = value.get("force").and_then(Value::as_bool).unwrap_or(false);
            let grace_ms = value.get("grace_ms").and_then(Value::as_u64).unwrap_or(600);
            match stop_in_daemon(state, name, force, grace_ms) {
                Ok(resp) => reply(&stream, &resp),
                Err(e) => reply(&stream, &json!({ "ok": false, "error": format!("{e:#}") })),
            }
        }
        "session_list" => {
            let list: Vec<Value> = state
                .sessions
                .lock()
                .unwrap()
                .values()
                .map(|managed| {
                    let screen = managed.shared.parser.lock().unwrap().screen().contents();
                    let quiet_ms = managed.shared.quiet_ms();
                    let screen_state = state::classify(&screen, quiet_ms, 8000);
                    let mut val = serde_json::to_value(&managed.entry).unwrap_or(Value::Null);
                    let host_alive = managed.shared.exit_code().is_none();
                    let asking = screen_state.name() == "asking";
                    let track = state.trackers.lock().unwrap();
                    match track.get(&managed.entry.name) {
                        Some(t) if !t.is_empty() => {
                            let subject = crate::fold::Subject {
                                name: &managed.entry.name,
                                role: managed.entry.role.as_deref(),
                            };
                            let folded =
                                t.fold(&subject, crate::hub::now_ms(), 8000, host_alive, asking);
                            val["state"] = json!(folded.name());
                            val["lifecycle"] = json!(true);
                            if let Some(tomb) = folded.tombstone() {
                                val["tombstone"] =
                                    serde_json::to_value(tomb).unwrap_or(Value::Null);
                            }
                        }
                        _ => {
                            // No wrapper events: screen/log heuristic, marked as inferred.
                            let st = if host_alive {
                                screen_state.name()
                            } else {
                                "gone"
                            };
                            val["state"] = json!(st);
                            val["lifecycle"] = json!(false);
                        }
                    }
                    drop(track);
                    val["quiet_ms"] = json!(quiet_ms);
                    val["ctx_pct"] = json!(state::extract_ctx_pct(&screen));
                    val["uptime_ms"] = json!(managed.shared.started.elapsed().as_millis() as u64);
                    val
                })
                .collect();
            reply(&stream, &json!({ "ok": true, "sessions": list }))
        }
        "session_events" => {
            let name = value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let track = state.trackers.lock().unwrap();
            let events: Vec<Value> = match track.get(name) {
                Some(t) => t
                    .events()
                    .iter()
                    .map(|e| serde_json::to_value(e).unwrap_or(Value::Null))
                    .collect(),
                None => Vec::new(),
            };
            reply(
                &stream,
                &json!({ "ok": true, "name": name, "events": events }),
            )
        }
        "signal_emit" => {
            let req: crate::wire::Request = match serde_json::from_value(value) {
                Ok(r) => r,
                Err(e) => {
                    return reply(
                        &stream,
                        &json!({ "ok": false, "error": format!("invalid signal_emit: {e}") }),
                    );
                }
            };
            if let crate::wire::Request::SignalEmit { mut signal } = req {
                if !crate::hub::valid_signal_name(&signal.name) {
                    return reply(
                        &stream,
                        &json!({ "ok": false, "error": format!("invalid signal name: {}", signal.name) }),
                    );
                }
                signal.ts_ms = crate::hub::now_ms();
                signal.seq = state.hub.next_seq();
                // Lifecycle events (wrapper/hook): fold them for the authoritative state.
                if let Some(agent) = crate::track::lifecycle_agent(&signal.name)
                    && let Ok(event) =
                        serde_json::from_value::<crate::fold::LifecycleEvent>(signal.data.clone())
                {
                    let mut trackers = state.trackers.lock().unwrap();
                    trackers.entry(agent.to_string()).or_default().push(event);
                }
                let mut delivered = state.hub.deliver_signal(&signal);
                if let Some(target) = signal.to.as_deref()
                    && let Some(managed) = state.session(target)
                {
                    delivered += managed.shared.hub.deliver_signal(&signal);
                }
                reply(&stream, &json!({ "ok": true, "delivered": delivered }))
            } else {
                reply(&stream, &json!({ "ok": false, "error": "unexpected op" }))
            }
        }
        "signal_listen" => {
            let req: crate::wire::Request = match serde_json::from_value(value) {
                Ok(r) => r,
                Err(e) => {
                    return reply(
                        &stream,
                        &json!({ "ok": false, "error": format!("invalid signal_listen: {e}") }),
                    );
                }
            };
            if let crate::wire::Request::SignalListen { names, types, corr } = req {
                let (tx, rx) = mpsc::channel();
                state.hub.add_signal_sub(names, types, corr, tx);
                reply(&stream, &json!({ "ok": true, "stream": true }))?;
                loop {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(frame) => {
                            let mut bytes = serde_json::to_vec(&frame)?;
                            bytes.push(b'\n');
                            let mut s = &stream;
                            if s.write_all(&bytes).is_err() || s.flush().is_err() {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if state.stopped.load(Ordering::Acquire) || state.hub.is_closed() {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                let mut end = serde_json::to_vec(&crate::wire::Frame::End)?;
                end.push(b'\n');
                let _ = (&stream).write_all(&end);
                Ok(())
            } else {
                reply(&stream, &json!({ "ok": false, "error": "unexpected op" }))
            }
        }
        "event_subscribe" => {
            let req: crate::wire::Request = match serde_json::from_value(value) {
                Ok(r) => r,
                Err(e) => {
                    return reply(
                        &stream,
                        &json!({ "ok": false, "error": format!("invalid event_subscribe: {e}") }),
                    );
                }
            };
            if let crate::wire::Request::EventSubscribe { kinds, replay } = req {
                let (tx, rx) = mpsc::channel();
                let replay_frame = if replay {
                    state
                        .hub
                        .last_event()
                        .filter(|ev| kinds.is_empty() || kinds.contains(&ev.kind))
                        .map(crate::wire::Frame::Event)
                } else {
                    None
                };
                state.hub.add_event_sub(kinds, tx);
                reply(&stream, &json!({ "ok": true, "stream": true }))?;
                if let Some(frame) = replay_frame {
                    let mut bytes = serde_json::to_vec(&frame)?;
                    bytes.push(b'\n');
                    let mut s = &stream;
                    s.write_all(&bytes)?;
                    s.flush()?;
                }
                loop {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(frame) => {
                            let mut bytes = serde_json::to_vec(&frame)?;
                            bytes.push(b'\n');
                            let mut s = &stream;
                            if s.write_all(&bytes).is_err() || s.flush().is_err() {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if state.stopped.load(Ordering::Acquire) || state.hub.is_closed() {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                let mut end = serde_json::to_vec(&crate::wire::Frame::End)?;
                end.push(b'\n');
                let _ = (&stream).write_all(&end);
                Ok(())
            } else {
                reply(&stream, &json!({ "ok": false, "error": "unexpected op" }))
            }
        }
        other => reply(
            &stream,
            &json!({ "ok": false, "error": format!("unknown daemon operation: {other}") }),
        ),
    }
}

fn open_in_daemon(state: &Arc<DaemonState>, mut req: OpenSessionRequest) -> Result<Value> {
    session::validate_name(&req.name)?;
    if req.command.is_empty() {
        anyhow::bail!("session_open requires a non-empty command");
    }
    if req.cols == 0 || req.rows == 0 {
        anyhow::bail!("terminal rows and columns must be greater than zero");
    }
    if state.session(&req.name).is_some() {
        anyhow::bail!(
            "a session named {:?} is already running; stop it or pick another name",
            req.name
        );
    }
    let socket = session::socket_for(&req.name)?;
    prepare_socket_parent(&socket)?;
    if commands::request_with_timeout(
        &socket,
        json!({ "op": "screen" }),
        Duration::from_millis(250),
    )
    .is_ok()
    {
        anyhow::bail!(
            "a session named {:?} is already running; stop it or pick another name",
            req.name
        );
    }
    let _ = fs::remove_file(&socket);

    req.env.push(("H1_SELF".into(), req.name.clone()));
    // Inherit the daemon's scope so every agent under it (and everything they
    // spawn) resolves to the same H1 instance.
    if !req.env.iter().any(|(k, _)| k == "H1_SCOPE") {
        req.env.push(("H1_SCOPE".into(), crate::scope::scope_key()));
    }
    let term_args = TerminalArgs {
        record: req.record.clone().map(PathBuf::from),
        cols: req.cols,
        rows: req.rows,
        cwd: req.cwd.clone().map(PathBuf::from),
        env: req.env.clone(),
    };
    let os_cmd: Vec<OsString> = req.command.iter().map(OsString::from).collect();
    let recorder = create_recorder(&term_args, &os_cmd)?;
    let (pty, writer) = open_pty(&term_args, &os_cmd)?;
    let child_pid = pty.child.process_id();
    let resizer = pty.resizer();
    let killer = pty.killer()?;
    let parser = Arc::new(Mutex::new(vt100::Parser::new(req.rows, req.cols, 0)));
    let stopped = Arc::new(AtomicBool::new(false));
    let listener = ipc::bind(&socket)?;

    let working_directory = req
        .cwd
        .clone()
        .or_else(|| env::current_dir().ok().map(|p| p.display().to_string()));
    let started_ms = now_ms() as u64;
    let entry = session::Entry {
        name: req.name.clone(),
        pid: std::process::id(),
        socket: socket.display().to_string(),
        command: req.command.clone(),
        cwd: working_directory.clone(),
        title: req.title.clone(),
        cols: req.cols,
        rows: req.rows,
        started_ms,
        role: req.role.clone(),
        parent: req.parent.clone(),
        model: req.model.clone(),
        brief: req.brief.clone(),
        resume_log: req.resume_log.clone(),
        new_cmd: req.new_cmd.clone(),
        ready_regex: req.ready_regex.clone(),
        auto_rearm: req.auto_rearm,
        env_names: req
            .env
            .iter()
            .map(|(k, _)| k.clone())
            .filter(|k| k != "H1_SELF")
            .collect(),
        child_pid,
        daemon: true,
    };
    let registration = session::register(&entry)?;

    let shared = Arc::new(control::HostShared {
        writer: writer.clone(),
        hub: Arc::new(crate::hub::Hub::new()),
        global_hub: Some(state.hub.clone()),
        parser: parser.clone(),
        ring: control::HostShared::new_ring(),
        attach_subs: Mutex::new(Vec::new()),
        output_notify: Arc::new((Mutex::new(0), Condvar::new())),
        guard_config: Mutex::new(req.guard.clone()),
        guard_runtime: Mutex::new(control::GuardRuntime {
            active_model: req.model.clone(),
            ..Default::default()
        }),
        resizer,
        recorder: recorder.clone(),
        stopped: stopped.clone(),
        activity: Mutex::new(control::Activity {
            last_output: Instant::now(),
            bytes: 0,
        }),
        exit_code: Mutex::new(None),
        killer: Mutex::new(killer),
        child_pid,
        daemon_managed: true,
        info: control::HostInfo {
            name: Some(req.name.clone()),
            title: req.title.clone(),
            command: req.command.clone(),
            cwd: working_directory,
            started_ms,
            pid: std::process::id(),
        },
        started: Instant::now(),
        handlers: AtomicUsize::new(0),
        watch: req.auto_rearm.then(|| {
            control::InputWatch::new(
                req.new_cmd
                    .as_deref()
                    .filter(|c| !c.trim().is_empty())
                    .unwrap_or("/new"),
            )
        }),
    });

    let managed = Arc::new(ManagedSession {
        shared: shared.clone(),
        socket: socket.clone(),
        entry: entry.clone(),
    });
    state
        .sessions
        .lock()
        .unwrap()
        .insert(req.name.clone(), managed);

    observe::start(&shared);
    // The daemon hosts the agent PTY itself: it IS the wrapper. Record lifecycle
    // first-hand; external hooks/wrappers can add more via `h1 signal lifecycle.<agent>`.
    state.push_lifecycle(
        &req.name,
        crate::fold::LifecycleEvent::Started {
            ts_ms: crate::hub::now_ms(),
        },
    );
    let listener_thread = {
        let shared = shared.clone();
        thread::spawn(move || control::serve_socket(listener, shared))
    };

    // PTY pump thread: owns `pty` and `registration`, cleans up when the child exits.
    let pump_state = state.clone();
    let pump_name = req.name.clone();
    let pump_socket = socket.clone();
    let trackers = state.trackers.clone();
    let pump_role = entry.role.clone();
    thread::spawn(move || {
        let _registration = registration;
        // Fallback turn signal for agents without hooks: throttled PTY activity.
        let mut last_activity = Instant::now();
        let result = pty.pump(handshake_input(&writer), |bytes| {
            if last_activity.elapsed().as_millis() >= 250 {
                last_activity = Instant::now();
                trackers
                    .lock()
                    .unwrap()
                    .entry(pump_name.clone())
                    .or_default()
                    .push(crate::fold::LifecycleEvent::Activity {
                        ts_ms: crate::hub::now_ms(),
                    });
            }
            shared.note_output(bytes);
            parser.lock().unwrap().process(bytes);
            if let Some(rec) = &recorder {
                rec.lock().unwrap().chunk("output", bytes)?;
            }
            Ok(())
        });
        let code = match result {
            Ok(c) => record_exit(recorder, c).unwrap_or(c),
            Err(_) => -1,
        };
        // KIA classification: an externally-requested stop is a kill, anything
        // else is a plain exit. Persist the tombstone either way.
        let was_stopped = shared.stopped.load(Ordering::Acquire);
        let event = if was_stopped {
            crate::fold::LifecycleEvent::Killed {
                cause: "stopped".into(),
                ts_ms: crate::hub::now_ms(),
            }
        } else {
            crate::fold::LifecycleEvent::Exited {
                code: Some(code),
                ts_ms: crate::hub::now_ms(),
            }
        };
        let _ = crate::tombstone::write(
            &session::session_dir(),
            &crate::fold::Tombstone {
                name: pump_name.clone(),
                role: pump_role,
                time_ms: crate::hub::now_ms(),
                cause: if was_stopped { "killed" } else { "exited" }.into(),
                exit_code: Some(code),
            },
        );
        pump_state.push_lifecycle(&pump_name, event);
        *shared.exit_code.lock().unwrap() = Some(code);
        shared.notify_state_change();
        observe::finish(&shared, code);
        // Short window so in-flight `wait`/`status` readers can see the final exit code,
        // unless already explicitly stopped.
        if !shared.stopped.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(120));
        }
        shared.stopped.store(true, Ordering::Release);
        shared.notify_state_change();
        shared.hub.close();
        let _ = listener_thread.join();
        let _ = fs::remove_file(&pump_socket);
        pump_state.sessions.lock().unwrap().remove(&pump_name);
    });

    Ok(json!({
        "ok": true,
        "name": req.name,
        "socket": socket.display().to_string(),
        "pid": std::process::id(),
        "child_pid": child_pid,
        "daemon": true,
    }))
}

fn stop_in_daemon(
    state: &Arc<DaemonState>,
    name: &str,
    force: bool,
    grace_ms: u64,
) -> Result<Value> {
    let Some(managed) = state.session(name) else {
        session::forget(name);
        if let Ok(sock) = session::socket_for(name) {
            let _ = fs::remove_file(sock);
        }
        return Ok(json!({ "ok": true, "already_gone": true }));
    };
    let result = control::terminate_session(&managed.shared, force, grace_ms);
    managed.shared.stopped.store(true, Ordering::Release);
    managed.shared.notify_state_change();
    managed.shared.hub.close();
    // Wait briefly for pump thread to reap child and clean up.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if state.session(name).is_none()
            && managed
                .shared
                .child_pid
                .is_none_or(control::process_is_dead)
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = fs::remove_file(&managed.socket);
    session::forget(name);
    state.sessions.lock().unwrap().remove(name);
    Ok(result)
}

/// Ensure the scope's daemon is up: if it does not answer `daemon_ping`, start
/// one (`h1 daemon run --socket <scope socket>`), one per scope, then wait
/// until it answers. Silent; returns `{"status", "pid"}`.
pub(crate) fn ensure_started(
    timeout: Duration,
    http: Option<&str>,
    token_env: Option<&str>,
    plan: Option<&Path>,
) -> Result<Value> {
    let socket = session::daemon_socket();
    if let Ok(resp) = commands::request_with_timeout(
        &socket,
        json!({ "op": "daemon_ping" }),
        Duration::from_millis(300),
    ) {
        return Ok(json!({ "status": "already_running", "pid": resp["pid"] }));
    }
    prepare_socket_parent(&socket)?;
    let exe = env::current_exe().context("failed to resolve h1 executable")?;
    let mut cmd = Command::new(&exe);
    cmd.args(["daemon", "run", "--socket"]).arg(&socket);
    if let Some(home) = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
    {
        cmd.current_dir(home);
    }
    // The daemonized child changes cwd to $HOME; pin its scope to the caller's
    // scope so the daemon and every session it hosts resolve the same
    // `<base>/scopes/<hash>` directory as the clients that started it.
    cmd.env("H1_SCOPE", crate::scope::scope_key());
    if let Some(http_addr) = http {
        cmd.args(["--http", http_addr]);
    }
    if let Some(tok) = token_env {
        cmd.args(["--token-env", tok]);
    }
    if let Some(plan) = plan {
        cmd.args(["--plan", &plan.to_string_lossy()]);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    conpty::stop_inheriting_std_handles();
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().context("failed to spawn h1 daemon")?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(resp) = commands::request_with_timeout(
            &socket,
            json!({ "op": "daemon_ping" }),
            Duration::from_millis(250),
        ) {
            return Ok(json!({ "status": "started", "pid": resp["pid"] }));
        }
        if let Some(status) = child.try_wait()? {
            return Err(anyhow!("h1 daemon exited before becoming ready ({status})"));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(anyhow!(
                "h1 daemon did not answer on {} within {}s",
                socket.display(),
                timeout.as_secs()
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn start_background(args: DaemonStartArgs) -> Result<i32> {
    let socket = session::daemon_socket();
    let started = ensure_started(
        Duration::from_secs(args.timeout),
        args.http.as_deref(),
        args.token_env.as_deref(),
        args.plan.as_deref(),
    )?;
    let pid = started["pid"].as_i64();
    if args.json {
        println!(
            "{}",
            json!({ "status": started["status"], "socket": socket, "pid": pid })
        );
    } else if started["status"] == "already_running" {
        println!(
            "h1 daemon already running (pid {}, socket {})",
            pid.unwrap_or_default(),
            socket.display()
        );
    } else {
        println!(
            "started h1 daemon (pid {}, socket {})",
            pid.unwrap_or_default(),
            socket.display()
        );
    }
    Ok(0)
}
fn stop_daemon(args: DaemonStopArgs) -> Result<i32> {
    let socket = session::daemon_socket();
    let pid_from_ping = commands::request_with_timeout(
        &socket,
        json!({ "op": "daemon_ping" }),
        Duration::from_millis(300),
    )
    .ok()
    .and_then(|v| v.get("pid").and_then(Value::as_u64))
    .map(|p| p as u32);

    if pid_from_ping.is_none() {
        let _ = fs::remove_file(&socket);
        let _ = fs::remove_file(session::daemon_pid_file());
        println!("h1 daemon is not running");
        return Ok(0);
    }

    let _ = commands::request_with_timeout(
        &socket,
        json!({ "op": "daemon_shutdown", "force": args.force }),
        Duration::from_secs(args.timeout.max(2)),
    );
    let deadline = Instant::now() + Duration::from_secs(args.timeout);
    while Instant::now() < deadline {
        if commands::request_with_timeout(
            &socket,
            json!({ "op": "daemon_ping" }),
            Duration::from_millis(150),
        )
        .is_err()
        {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    if let Some(pid) = pid_from_ping {
        // Wait briefly for graceful process exit after socket closes.
        let exit_deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < exit_deadline && !control::process_is_dead(pid) {
            thread::sleep(Duration::from_millis(15));
        }
        if !control::process_is_dead(pid) {
            #[cfg(unix)]
            control::signal_process_group(pid, libc::SIGKILL);
            #[cfg(windows)]
            control::kill_pid_tree_force(pid);
            let kill_deadline = Instant::now() + Duration::from_millis(1000);
            while Instant::now() < kill_deadline && !control::process_is_dead(pid) {
                thread::sleep(Duration::from_millis(15));
            }
        }
    }
    let _ = fs::remove_file(&socket);
    let _ = fs::remove_file(session::daemon_pid_file());
    println!("stopped h1 daemon");
    Ok(0)
}

fn status_daemon(args: DaemonStatusArgs) -> Result<i32> {
    let socket = session::daemon_socket();
    match commands::request_with_timeout(
        &socket,
        json!({ "op": "daemon_status" }),
        Duration::from_millis(500),
    ) {
        Ok(resp) => {
            if args.json {
                println!("{resp}");
            } else {
                println!(
                    "daemon:      running (pid {}, up {})",
                    resp["pid"],
                    commands::human_duration(resp["uptime_ms"].as_u64().unwrap_or(0))
                );
                println!("socket:      {}", resp["socket"].as_str().unwrap_or("-"));
                if let Some(mode) = resp.get("socket_mode").and_then(Value::as_str) {
                    println!("permissions: {mode}");
                }
                println!("sessions:    {}", resp["session_count"]);
                println!("subscribers: {}", resp["subscribers"]);
            }
            Ok(0)
        }
        Err(_) => {
            if args.json {
                println!(
                    "{}",
                    json!({ "ok": false, "running": false, "socket": socket.display().to_string() })
                );
            } else {
                println!("daemon:      stopped (socket {})", socket.display());
                println!("hint:        run `h1 daemon start`");
            }
            Ok(1)
        }
    }
}

fn install_daemon(args: DaemonInstallArgs) -> Result<i32> {
    let exe = env::current_exe().context("failed to resolve h1 executable")?;
    #[cfg(target_os = "linux")]
    {
        let unit = format!(
            "[Unit]\n\
             Description=h1 persistent PTY session daemon\n\
             After=default.target\n\n\
             [Service]\n\
             Type=simple\n\
             ExecStart={} daemon run\n\
             Restart=on-failure\n\
             RestartSec=1\n\
             UMask=0077\n\n\
             [Install]\n\
             WantedBy=default.target\n",
            exe.display()
        );
        if args.print_only {
            print!("{unit}");
            return Ok(0);
        }
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME is not set"))?;
        let unit_dir = home.join(".config/systemd/user");
        fs::create_dir_all(&unit_dir)?;
        let unit_path = unit_dir.join("h1-daemon.service");
        fs::write(&unit_path, &unit)?;
        println!("wrote {}", unit_path.display());
        let reload = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
        let enable = Command::new("systemctl")
            .args(["--user", "enable", "--now", "h1-daemon.service"])
            .status();
        if reload.is_ok_and(|s| s.success()) && enable.is_ok_and(|s| s.success()) {
            println!("enabled and started h1-daemon.service via systemd --user");
        } else {
            println!(
                "hint: enable with `systemctl --user daemon-reload && systemctl --user enable --now h1-daemon.service`"
            );
        }
        Ok(0)
    }
    #[cfg(windows)]
    {
        let cmdline = format!(
            "schtasks /Create /TN \"h1-daemon\" /SC ONLOGON /TR \"\\\"{}\\\" daemon run\" /RL LIMITED /F",
            exe.display()
        );
        if args.print_only {
            println!("{cmdline}");
            return Ok(0);
        }
        let status = Command::new("schtasks")
            .args([
                "/Create",
                "/TN",
                "h1-daemon",
                "/SC",
                "ONLOGON",
                "/TR",
                &format!("\"{}\" daemon run", exe.display()),
                "/RL",
                "LIMITED",
                "/F",
            ])
            .status()?;
        if status.success() {
            println!("installed Scheduled Task h1-daemon");
            Ok(0)
        } else {
            Err(anyhow!(
                "failed to install Scheduled Task; run:\n  {cmdline}"
            ))
        }
    }
    #[cfg(all(not(target_os = "linux"), not(windows)))]
    {
        let _ = args;
        println!(
            "Run `{} daemon start` or configure your launch agent to run `{} daemon run`.",
            exe.display(),
            exe.display()
        );
        Ok(0)
    }
}
