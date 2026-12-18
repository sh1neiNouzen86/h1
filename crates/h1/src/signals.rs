//! `h1 signal emit|listen` (wire contract: `wire.rs`).
//!
//! `emit` delivers a signal to the listeners registered in each target host;
//! `listen` registers in one host and prints each `Frame` as one JSON line.
//! All state lives in the hosts; this module only speaks the socket protocol.

use super::*;

#[derive(Debug, Args)]
pub(crate) struct SignalArgs {
    #[command(subcommand)]
    pub action: SignalAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SignalAction {
    /// Deliver a signal to the listeners of one session (`--to`) or of every session (`--all`).
    Emit(SignalEmitArgs),
    /// Send a signal with optional correlation ID, PTY injection, and millisecond `--wait-reply`.
    Send(SignalSendArgs),
    /// Listen for signals in one session and print each frame as one JSON line.
    Listen(SignalListenArgs),
}

#[derive(Debug, Args)]
pub(crate) struct SignalEmitArgs {
    /// Emitting session name; defaults to $H1_SELF.
    #[arg(long, short = 'n', value_name = "NAME")]
    pub from: Option<String>,
    /// Receiving session name.
    #[arg(long = "to", value_name = "APP", conflicts_with = "all")]
    pub to: Option<String>,
    /// Deliver to every session in the registry.
    #[arg(long)]
    pub all: bool,
    /// Signal name, e.g. `data.ready`.
    #[arg(value_name = "NAME")]
    pub signal_name: String,
    /// Payload type label; defaults to `text` with `--text`, otherwise `json`.
    #[arg(long = "type", value_name = "T")]
    pub kind: Option<String>,
    /// Payload as a JSON value.
    #[arg(long, value_name = "JSON", conflicts_with = "text")]
    pub data: Option<String>,
    /// Payload as plain text.
    #[arg(long, value_name = "TEXT")]
    pub text: Option<String>,
    /// Correlation ID for request/reply routing.
    #[arg(long, value_name = "ID")]
    pub corr: Option<String>,
    /// Explicit session name where replies should be directed.
    #[arg(long = "reply-to", value_name = "APP")]
    pub reply_to: Option<String>,
    /// Also inject a compact signal notification line into the recipient's PTY stdin.
    #[arg(long = "inject-pty")]
    pub inject_pty: bool,
}

#[derive(Debug, Args)]
pub(crate) struct SignalSendArgs {
    /// Emitting session name; defaults to $H1_SELF.
    #[arg(long, short = 'n', value_name = "NAME")]
    pub from: Option<String>,
    /// Receiving session name.
    #[arg(long = "to", value_name = "APP", required = true)]
    pub to: String,
    /// Signal name, e.g. `task.request` (defaults to `msg`).
    #[arg(value_name = "NAME", default_value = "msg")]
    pub signal_name: String,
    /// Payload type label; defaults to `text` with `--text`, otherwise `json`.
    #[arg(long = "type", value_name = "T")]
    pub kind: Option<String>,
    /// Payload as a JSON value.
    #[arg(long, value_name = "JSON", conflicts_with = "text")]
    pub data: Option<String>,
    /// Payload as plain text.
    #[arg(long, value_name = "TEXT")]
    pub text: Option<String>,
    /// Correlation ID for matching the reply (`--wait-reply` auto-generates one if omitted).
    #[arg(long, value_name = "ID")]
    pub corr: Option<String>,
    /// Explicit reply target session name (defaults to `--from` / `$H1_SELF`).
    #[arg(long = "reply-to", value_name = "APP")]
    pub reply_to: Option<String>,
    /// Also inject a compact prompt line into the recipient's PTY stdin.
    #[arg(long = "inject-pty")]
    pub inject_pty: bool,
    /// Wait up to TIMEOUT_MS milliseconds for a reply signal carrying the same `--corr` ID (exit 124 on timeout).
    #[arg(long = "wait-reply", value_name = "TIMEOUT_MS")]
    pub wait_reply: Option<u64>,
}

#[derive(Debug, Args)]
pub(crate) struct SignalListenArgs {
    #[command(flatten)]
    pub connection: SocketArgs,
    /// Only signals with this name. Repeatable; left out matches all names.
    #[arg(long = "signal", value_name = "N")]
    pub names: Vec<String>,
    /// Only signals with this type. Repeatable; left out matches all types.
    #[arg(long = "type", value_name = "T")]
    pub types: Vec<String>,
    /// Only signals matching this correlation ID.
    #[arg(long, value_name = "ID")]
    pub corr: Option<String>,
    /// Exit after printing this many signal frames.
    #[arg(long, value_name = "N")]
    pub count: Option<usize>,
    /// Give up after this many milliseconds (exit status 0, like a stream end).
    #[arg(long = "timeout-ms", value_name = "MS")]
    pub timeout_ms: Option<u64>,
}

pub(crate) fn run(args: SignalArgs) -> Result<i32> {
    match args.action {
        SignalAction::Emit(args) => emit(args),
        SignalAction::Send(args) => send_signal(args),
        SignalAction::Listen(args) => listen(args),
    }
}

fn resolve_from(flag: Option<String>, env_value: Option<String>) -> Option<String> {
    flag.filter(|value| !value.is_empty())
        .or_else(|| env_value.filter(|value| !value.is_empty()))
}

fn resolve_payload(
    kind: Option<&str>,
    data: Option<&str>,
    text: Option<&str>,
) -> Result<(String, Value)> {
    let payload = match (data, text) {
        (Some(raw), _) => serde_json::from_str(raw).context("invalid --data: not valid JSON")?,
        (_, Some(text)) => Value::String(text.to_owned()),
        _ => Value::Null,
    };
    let kind = kind
        .map(str::to_owned)
        .unwrap_or_else(|| if text.is_some() { "text" } else { "json" }.to_owned());
    Ok((kind, payload))
}

fn emit_request_full(
    name: &str,
    kind: &str,
    from: Option<String>,
    corr: Option<String>,
    reply_to: Option<String>,
    inject_pty: bool,
    data: Value,
) -> Result<Value> {
    let request = crate::wire::Request::SignalEmit {
        signal: crate::wire::Signal {
            name: name.to_owned(),
            kind: kind.to_owned(),
            from,
            to: None,
            corr,
            reply_to,
            inject_pty,
            data,
            ts_ms: 0,
            seq: 0,
        },
    };
    Ok(serde_json::to_value(request)?)
}

#[cfg(test)]
fn emit_request(name: &str, kind: &str, from: Option<String>, data: Value) -> Result<Value> {
    emit_request_full(name, kind, from, None, None, false, data)
}

fn emit(args: SignalEmitArgs) -> Result<i32> {
    if !crate::hub::valid_signal_name(&args.signal_name) {
        return Err(anyhow!(
            "invalid signal name {:?}: use 1 to 64 letters, digits, '.', '_' or '-'",
            args.signal_name
        ));
    }
    let (kind, data) = resolve_payload(
        args.kind.as_deref(),
        args.data.as_deref(),
        args.text.as_deref(),
    )?;
    let from = resolve_from(args.from.clone(), env::var("H1_SELF").ok());
    let targets: Vec<(String, PathBuf)> = if args.all {
        let found: Vec<(String, PathBuf)> = session::entries()
            .into_iter()
            .map(|entry| {
                let socket = PathBuf::from(&entry.socket);
                (entry.name, socket)
            })
            .collect();
        if found.is_empty() {
            return Err(anyhow!("no sessions are running"));
        }
        found
    } else if let Some(to) = &args.to {
        vec![(to.clone(), session::socket_for(to)?)]
    } else {
        return Err(anyhow!("signal emit needs --to APP or --all"));
    };
    for (target, socket) in &targets {
        let response = request(
            socket,
            emit_request_full(
                &args.signal_name,
                &kind,
                from.clone(),
                args.corr.clone(),
                args.reply_to.clone(),
                args.inject_pty,
                data.clone(),
            )?,
        )?;
        let delivered = response
            .get("delivered")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        println!("{}", json!({ "to": target, "delivered": delivered }));
    }
    Ok(0)
}

/// Low-latency typed `request/reply` signal delivery:
/// when `--wait-reply <ms>` is set, registers a correlation-filtered push listener BEFORE emitting
/// so the round-trip resolves in milliseconds with zero polling and zero race conditions.
fn send_signal(args: SignalSendArgs) -> Result<i32> {
    if !crate::hub::valid_signal_name(&args.signal_name) {
        return Err(anyhow!(
            "invalid signal name {:?}: use 1 to 64 letters, digits, '.', '_' or '-'",
            args.signal_name
        ));
    }
    let (kind, data) = resolve_payload(
        args.kind.as_deref(),
        args.data.as_deref(),
        args.text.as_deref(),
    )?;
    let from = resolve_from(args.from.clone(), env::var("H1_SELF").ok());
    let corr = args.corr.clone().or_else(|| {
        args.wait_reply
            .map(|_| format!("corr-{}-{}", std::process::id(), crate::hub::now_ms()))
    });
    let reply_to = args.reply_to.clone().or_else(|| from.clone());

    let Some(wait_ms) = args.wait_reply else {
        let socket = session::socket_for(&args.to)?;
        let response = request(
            &socket,
            emit_request_full(
                &args.signal_name,
                &kind,
                from,
                corr.clone(),
                reply_to,
                args.inject_pty,
                data,
            )?,
        )?;
        let delivered = response
            .get("delivered")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        println!(
            "{}",
            json!({ "to": args.to, "corr": corr, "delivered": delivered })
        );
        return Ok(0);
    };

    let corr_id = corr.unwrap();
    // Choose reply listener socket: reply_to session if live, else daemon.sock, else target socket.
    let mut listen_sockets: Vec<PathBuf> = Vec::new();
    if let Some(ref rt) = reply_to
        && let Ok(sock) = session::socket_for(rt)
        && sock.exists()
    {
        listen_sockets.push(sock);
    }
    let daemon_sock = session::daemon_socket();
    if daemon::is_running() && !listen_sockets.contains(&daemon_sock) {
        listen_sockets.push(daemon_sock);
    }
    if listen_sockets.is_empty() {
        listen_sockets.push(session::socket_for(&args.to)?);
    }

    // Step 1: open and handshake the push reply listener BEFORE emitting (zero race!).
    let listen_req = crate::wire::Request::SignalListen {
        names: Vec::new(),
        types: Vec::new(),
        corr: Some(corr_id.clone()),
    };
    let mut listen_msg = serde_json::to_vec(&serde_json::to_value(&listen_req)?)?;
    listen_msg.push(b'\n');

    let (tx, rx) = mpsc::channel::<String>();
    let mut opened = 0usize;
    for sock in listen_sockets {
        let Ok(stream) = ipc::connect(&sock) else {
            continue;
        };
        if (&stream).write_all(&listen_msg).is_err() || (&stream).flush().is_err() {
            continue;
        }
        let mut reader = BufReader::new(stream);
        let mut handshake = String::new();
        let accepted = matches!(reader.read_line(&mut handshake), Ok(n) if n > 0)
            && serde_json::from_str::<Value>(handshake.trim())
                .ok()
                .and_then(|v| v.get("ok").and_then(Value::as_bool))
                == Some(true);
        if !accepted {
            continue;
        }
        opened += 1;
        let tx = tx.clone();
        thread::spawn(move || {
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if tx.send(trimmed.to_owned()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    drop(tx);
    if opened == 0 {
        return Err(anyhow!(
            "no reply listener socket available (start `h1 daemon start` or pass `-n <sender>`)"
        ));
    }

    // Step 2: emit the request signal to the recipient.
    let target_socket = session::socket_for(&args.to)?;
    let _emit_resp = request(
        &target_socket,
        emit_request_full(
            &args.signal_name,
            &kind,
            from.clone(),
            Some(corr_id.clone()),
            reply_to.clone(),
            args.inject_pty,
            data,
        )?,
    )?;

    // Step 3: wait for the first reply signal frame matching `corr_id` (skipping our own echo if
    // the daemon hub also mirrored the outbound request).
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            eprintln!("timed out waiting for reply (corr={corr_id}) after {wait_ms}ms");
            return Ok(124);
        };
        match rx.recv_timeout(remaining) {
            Ok(line) => {
                let Ok(val) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if val.get("frame").and_then(Value::as_str) != Some("signal") {
                    continue;
                }
                // Ignore the outbound request itself if mirrored on daemon.sock.
                if val.get("to").and_then(Value::as_str) == Some(args.to.as_str())
                    && val.get("name").and_then(Value::as_str) == Some(args.signal_name.as_str())
                    && val.get("from").and_then(Value::as_str) == from.as_deref()
                {
                    continue;
                }
                println!("{line}");
                io::stdout().flush()?;
                return Ok(0);
            }
            Err(_) => {
                eprintln!("timed out waiting for reply (corr={corr_id}) after {wait_ms}ms");
                return Ok(124);
            }
        }
    }
}

fn listen(args: SignalListenArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let request = crate::wire::Request::SignalListen {
        names: args.names.clone(),
        types: args.types.clone(),
        corr: args.corr.clone(),
    };
    stream_many(vec![socket], request, args.count, args.timeout_ms, true)?;
    Ok(0)
}

/// Opens a streaming operation on every socket, prints each frame as one JSON line (merged, in
/// arrival order) until `count` frames were printed, `timeout_ms` passed, or every stream ended.
/// `strict`: a socket that does not answer is an error (one named target); otherwise it is skipped
/// (`--all`, where sessions may disappear while the command starts).
pub(crate) fn stream_many(
    sockets: Vec<PathBuf>,
    request: crate::wire::Request,
    count: Option<usize>,
    timeout_ms: Option<u64>,
    strict: bool,
) -> Result<()> {
    let mut message = serde_json::to_vec(&serde_json::to_value(request)?)?;
    message.push(b'\n');
    // One reader thread per stream: the local-socket stream has no portable read timeout, so lines
    // arrive over a channel and the deadline is enforced here. `None` marks a stream that ended.
    let (sender, receiver) = mpsc::channel::<Option<String>>();
    let mut open = 0usize;
    for socket in sockets {
        let connected = ipc::connect(&socket)
            .with_context(|| format!("failed to connect to {}", socket.display()))
            .and_then(|stream| {
                (&stream).write_all(&message)?;
                (&stream).flush()?;
                Ok(stream)
            });
        let stream = match connected {
            Ok(stream) => stream,
            Err(error) if strict => return Err(error),
            Err(_) => continue,
        };
        open += 1;
        let sender = sender.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(&stream);
            let mut handshake = String::new();
            let accepted = matches!(reader.read_line(&mut handshake), Ok(n) if n > 0)
                && serde_json::from_str::<Value>(handshake.trim())
                    .ok()
                    .and_then(|value| value.get("ok").and_then(Value::as_bool))
                    == Some(true);
            if accepted {
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if sender.send(Some(line)).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
            let _ = sender.send(None);
        });
    }
    drop(sender);
    if open == 0 {
        return if strict {
            Err(anyhow!("no stream could be opened"))
        } else {
            Ok(())
        };
    }
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut printed = 0usize;
    while open > 0 && count.is_none_or(|count| printed < count) {
        let item = match deadline {
            Some(deadline) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                match receiver.recv_timeout(remaining) {
                    Ok(item) => item,
                    Err(_) => break,
                }
            }
            None => match receiver.recv() {
                Ok(item) => item,
                Err(_) => break,
            },
        };
        let Some(line) = item else {
            open -= 1;
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ended = serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|value| {
                value
                    .get("frame")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .as_deref()
            == Some("end");
        if ended {
            continue;
        }
        println!("{trimmed}");
        io::stdout().flush()?;
        printed += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_from_and_emit_request() {
        let (kind, data) = resolve_payload(None, None, Some("ready")).unwrap();
        assert_eq!(kind, "text");
        assert_eq!(data, json!("ready"));
        let (kind, data) = resolve_payload(Some("metric"), Some("{\"n\":1}"), None).unwrap();
        assert_eq!(kind, "metric");
        assert_eq!(data, json!({ "n": 1 }));
        assert!(resolve_payload(None, Some("{nope"), None).is_err());
        let (kind, data) = resolve_payload(None, None, None).unwrap();
        assert_eq!(kind, "json");
        assert_eq!(data, Value::Null);
        let value = emit_request(
            "data.ready",
            "text",
            Some("producer".into()),
            json!("ready"),
        )
        .unwrap();
        assert_eq!(value["op"], "signal_emit");
        assert_eq!(value["signal"]["name"], "data.ready");
        assert_eq!(value["signal"]["type"], "text");
        assert_eq!(value["signal"]["from"], "producer");
        assert_eq!(value["signal"]["data"], "ready");
        assert_eq!(
            resolve_from(Some("a".into()), Some("b".into())),
            Some("a".into())
        );
        assert_eq!(resolve_from(None, Some("b".into())), Some("b".into()));
        assert_eq!(resolve_from(Some(String::new()), None), None);
    }
}
