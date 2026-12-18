//! Client commands (spec 007): everything that drives a running host through its control socket.
//!
//! Each command prefers the host's own operation (`status`, `wait`, `screen_json`, `stop`) and, when
//! the host is older and answers "unknown operation", does the same job itself with `send` and
//! `screen`, so a new client works with hosts that are already running.

use std::collections::HashSet;

use super::*;
use state::{State, WaitSpec};

/// A host that does not know the operation that was asked for (it predates it).
#[derive(Debug)]
pub(crate) struct UnknownOperation(pub String);

impl std::fmt::Display for UnknownOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "host rejected request: {}", self.0)
    }
}

impl std::error::Error for UnknownOperation {}

fn is_unknown_operation(error: &anyhow::Error) -> bool {
    error.downcast_ref::<UnknownOperation>().is_some()
}

/// Exit status of `ask` and `wait` when the time ran out (the same as `timeout(1)`).
const EXIT_TIMED_OUT: i32 = 124;
/// Exit status of `ask` and `wait` when the hosted program ended first.
const EXIT_PROGRAM_ENDED: i32 = 125;

fn send_bytes(socket: &Path, data: Vec<u8>) -> Result<()> {
    request(socket, json!({ "op": "send", "data": data }))?;
    Ok(())
}

/// Like `send_bytes`, but the host's auto re-arm watcher does not see this input: it is h1's own
/// new-session command, which the same code path is already about to follow with a re-arm.
fn send_bytes_unwatched(socket: &Path, data: Vec<u8>) -> Result<()> {
    request(
        socket,
        json!({ "op": "send", "data": data, "watch": false }),
    )?;
    Ok(())
}

/// `request` that gives up after `timeout`, for looking at hosts that may be hung.
pub(crate) fn request_with_timeout(
    socket: &Path,
    value: Value,
    timeout: Duration,
) -> Result<Value> {
    let (sender, receiver) = mpsc::channel();
    let socket = socket.to_path_buf();
    thread::spawn(move || {
        let _ = sender.send(request(&socket, value));
    });
    receiver
        .recv_timeout(timeout)
        .map_err(|_| anyhow!("no answer within {} ms", timeout.as_millis()))?
}

/// `Ok(None)` for a host without the `status` operation.
pub(crate) fn host_status(socket: &Path) -> Result<Option<Value>> {
    match request(socket, json!({ "op": "status" })) {
        Ok(value) => Ok(Some(value)),
        Err(error) if is_unknown_operation(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn application_cursor(socket: &Path) -> bool {
    host_status(socket)
        .ok()
        .flatten()
        .and_then(|status| status.get("application_cursor").and_then(Value::as_bool))
        .unwrap_or(false)
}

fn read_screen(socket: &Path) -> Result<String> {
    let response = request(socket, json!({ "op": "screen" }))?;
    Ok(response
        .get("screen")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned())
}

/// The text to type: the argument, or the contents of `--file` without its final line break (the
/// Enter key is a separate decision).
fn text_argument(text: &str, file: &Option<PathBuf>) -> Result<String> {
    match file {
        Some(path) => {
            let mut content = fs::read_to_string(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            while content.ends_with('\n') || content.ends_with('\r') {
                content.pop();
            }
            Ok(content)
        }
        None => Ok(text.to_owned()),
    }
}

/// Types `text`, in pieces of `typing.chunk` characters when pacing is on. Pieces never split a
/// character.
fn type_text(socket: &Path, text: &str, typing: &Typing) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    if typing.chunk == 0 {
        return send_bytes(socket, text.as_bytes().to_vec());
    }
    let characters: Vec<char> = text.chars().collect();
    for (index, piece) in characters.chunks(typing.chunk).enumerate() {
        if index > 0 {
            thread::sleep(typing.pause);
        }
        send_bytes(socket, piece.iter().collect::<String>().into_bytes())?;
    }
    Ok(())
}

fn read_clipboard() -> Result<String> {
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbpaste", &[])];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-o", "-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--output"]),
    ];
    #[cfg(windows)]
    let candidates: &[(&str, &[&str])] = &[(
        "powershell",
        &["-NoProfile", "-Command", "Get-Clipboard -Raw"],
    )];
    for (prog, args) in candidates {
        if let Ok(output) = Command::new(prog).args(*args).output()
            && output.status.success()
        {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            while text.ends_with('\n') || text.ends_with('\r') {
                text.pop();
            }
            return Ok(text);
        }
    }
    Err(anyhow!(
        "failed to read system clipboard (install wl-paste, xclip, xsel, or pbpaste)"
    ))
}

fn read_stdin_text() -> Result<String> {
    let mut content = String::new();
    io::stdin()
        .read_to_string(&mut content)
        .context("failed to read prompt from stdin")?;
    while content.ends_with('\n') || content.ends_with('\r') {
        content.pop();
    }
    Ok(content)
}

fn bracketed_paste_enabled(socket: &Path) -> bool {
    host_status(socket)
        .ok()
        .flatten()
        .and_then(|status| status.get("bracketed_paste").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// Wraps `text` in XTerm bracketed paste delimiters (`\x1b[200~...\x1b[201~`).
/// Sanitizes any embedded `\x1b[201~` terminator so a 10 KB+ markdown prompt can never
/// break out of paste mode early.
pub(crate) fn wrap_bracketed_paste(text: &str) -> Vec<u8> {
    let safe = text.replace("\x1b[201~", "");
    let mut out = Vec::with_capacity(safe.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(safe.as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out
}

pub(crate) fn send(args: SendArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let text = if args.stdin {
        read_stdin_text()?
    } else if args.from_clipboard {
        read_clipboard()?
    } else {
        text_argument(&args.text, &args.file)?
    };
    let typing = args.typing.resolve();
    let use_bracketed = if args.no_bracketed_paste {
        false
    } else if args.bracketed_paste {
        true
    } else {
        !text.is_empty() && bracketed_paste_enabled(&socket)
    };
    let mut tail = Vec::new();
    if !args.keys.is_empty() {
        tail.extend(keys::encode(&args.keys, application_cursor(&socket))?);
    }
    let wants_submit = (args.enter || args.submit) && !args.no_submit;
    if wants_submit {
        tail.push(0x0d);
    }
    if args.ctrl_c {
        tail.push(0x03);
    }
    if args.ctrl_d {
        tail.push(0x04);
    }
    if use_bracketed && !text.is_empty() {
        let payload = wrap_bracketed_paste(&text);
        // Send large payloads in safe 4 KiB chunks so PTY kernel buffers never drop bytes.
        for chunk in payload.chunks(4096) {
            send_bytes(&socket, chunk.to_vec())?;
        }
        if !tail.is_empty() {
            let settle = args
                .settle_ms
                .map(Duration::from_millis)
                .unwrap_or_else(|| {
                    if !typing.enter_delay.is_zero() {
                        typing.enter_delay
                    } else {
                        Duration::from_millis(100)
                    }
                });
            if !settle.is_zero() {
                thread::sleep(settle);
            }
            send_bytes(&socket, tail)?;
        }
        return Ok(0);
    }
    let settle_delay = args
        .settle_ms
        .map(Duration::from_millis)
        .unwrap_or(typing.enter_delay);
    if typing.chunk == 0 && settle_delay.is_zero() {
        // Everything in one write, exactly as before spec 007.
        let mut data = text.into_bytes();
        data.extend(tail);
        send_bytes(&socket, data)?;
        return Ok(0);
    }
    let typed = !text.is_empty();
    type_text(&socket, &text, &typing)?;
    if !tail.is_empty() {
        if typed && !settle_delay.is_zero() {
            thread::sleep(settle_delay);
        }
        send_bytes(&socket, tail)?;
    }
    Ok(0)
}

pub(crate) fn key(args: KeyArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let bytes = keys::encode(&args.keys, application_cursor(&socket))?;
    send_bytes(&socket, bytes)?;
    Ok(0)
}

enum Outcome {
    Met(String),
    TimedOut(String),
    /// The program ended; the last screen and, when known, its exit code.
    Ended(String, Option<i32>),
}

/// Waits on the host (one request). `min_wait` is how long to wait at least, whatever the screen shows.
fn wait_for(
    socket: &Path,
    spec: &WaitSpec,
    timeout: Duration,
    min_wait: Duration,
) -> Result<Outcome> {
    let request_body = json!({
        "op": "wait", "spec": spec,
        "timeout_ms": timeout.as_millis() as u64, "min_wait_ms": min_wait.as_millis() as u64,
    });
    match request(socket, request_body) {
        Ok(response) => {
            let screen = response
                .get("screen")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if response.get("met").and_then(Value::as_bool) == Some(true) {
                Ok(Outcome::Met(screen))
            } else if response.get("exited").and_then(Value::as_bool) == Some(true) {
                let code = response
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .map(|code| code as i32);
                Ok(Outcome::Ended(screen, code))
            } else {
                Ok(Outcome::TimedOut(screen))
            }
        }
        Err(error) if is_unknown_operation(&error) => poll_wait(socket, spec, timeout, min_wait),
        // The host went away while we waited: the program ended and the host with it.
        Err(_) if request(socket, json!({ "op": "screen" })).is_err() => {
            Ok(Outcome::Ended(String::new(), None))
        }
        Err(error) => Err(error),
    }
}

/// The same wait for hosts without the `wait` operation: it looks at the screen, and treats a
/// screen that has stopped changing as quiet.
fn poll_wait(
    socket: &Path,
    spec: &WaitSpec,
    timeout: Duration,
    min_wait: Duration,
) -> Result<Outcome> {
    let compiled = spec.compile()?;
    let begun = Instant::now();
    let mut last = String::new();
    let mut changed = Instant::now();
    loop {
        let screen = match read_screen(socket) {
            Ok(screen) => screen,
            Err(_) => return Ok(Outcome::Ended(last, None)),
        };
        if screen != last {
            last = screen.clone();
            changed = Instant::now();
        }
        if begun.elapsed() >= min_wait
            && compiled.met(&screen, changed.elapsed().as_millis() as u64)
        {
            return Ok(Outcome::Met(screen));
        }
        if begun.elapsed() >= timeout {
            return Ok(Outcome::TimedOut(screen));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn show(screen: &str, tail: usize) {
    if tail == 0 {
        println!("{screen}");
    } else {
        println!("{}", state::tail_lines(screen, tail));
    }
}

/// Prints the final screen and returns the exit status for an outcome.
fn finish(outcome: Outcome, tail: usize, quiet: bool) -> i32 {
    let (screen, code) = match outcome {
        Outcome::Met(screen) => (screen, 0),
        Outcome::TimedOut(screen) => {
            if !quiet {
                eprintln!("timed out waiting");
            }
            (screen, EXIT_TIMED_OUT)
        }
        Outcome::Ended(screen, exit_code) => {
            if !quiet {
                match exit_code {
                    Some(code) => eprintln!("the program ended with exit code {code}"),
                    None => eprintln!("the program ended"),
                }
            }
            (screen, EXIT_PROGRAM_ENDED)
        }
    };
    if !quiet && !screen.is_empty() {
        show(&screen, tail);
    }
    code
}

/// Sends `text` plus Enter, then waits: until the screen has been quiet for `idle_ms` (the default),
/// or until `--until` matches, or until a dialog shows (`--asking`).
pub(crate) fn ask(args: AskArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let text = text_argument(&args.text, &args.file)?;
    let typing = args.typing.resolve();
    let sent = !text.is_empty();
    if sent {
        type_text(&socket, &text, &typing)?;
        if !typing.enter_delay.is_zero() {
            thread::sleep(typing.enter_delay);
        }
        send_bytes(&socket, vec![0x0d])?;
    }
    let by_pattern = !args.until.is_empty() || args.asking;
    let spec = WaitSpec {
        idle_ms: (!by_pattern).then_some(args.idle_ms),
        patterns: args.until,
        asking: args.asking,
        gone: Vec::new(),
    };
    // After typing, give the program time to react before a quiet screen counts as its answer.
    let min_wait = if !sent {
        Duration::ZERO
    } else if by_pattern {
        Duration::from_millis(250)
    } else {
        Duration::from_millis(args.idle_ms)
    };
    let outcome = wait_for(&socket, &spec, Duration::from_secs(args.timeout), min_wait)?;
    Ok(finish(outcome, args.tail, false))
}

/// `h1 renew -n NAME`: renew a live named session without losing its context pointers.
/// Sends the entry's `new_cmd` (default `/new`) plus Enter, waits for `ready_regex` with
/// 2s idle bounded by `--timeout`, then paced-types (50/150/800) the resume prompt plus
/// exactly ONE Enter. The prompt is ONE single line: the header, the last 5 lines of
/// `resume_log` and the brief piece, newline-collapsed and joined with single spaces.
/// A brief whose trimmed content exceeds 2000 chars is not inlined; its piece is
/// `read <brief path> and continue` instead. Rearm is confirmed when the screen differs
/// from the pre-rearm baseline; if it does not, renew fails with a one-line reason and
/// exit 1, with no second Enter sent.
pub(crate) fn renew(args: RenewCmdArgs) -> Result<i32> {
    renew_with(&args.name, args.brief.as_deref(), args.timeout, true, false)
}

/// The host calls this when the person (or `h1 send`) submitted the new-session command in a lab
/// opened with `--auto-rearm`: the command is already typed, so only the re-arm remains. Quiet,
/// because the host's own console may be the terminal the person is looking at.
pub(crate) fn auto_rearm(name: &str) -> Result<i32> {
    renew_with(name, None, 60, false, true)
}

fn renew_with(
    name: &str,
    brief_override: Option<&str>,
    timeout_secs: u64,
    send_new_cmd: bool,
    quiet: bool,
) -> Result<i32> {
    let fail = |reason: String| -> Result<i32> {
        if !quiet {
            eprintln!("renew failed: {reason}");
        }
        Ok(1)
    };
    let Some(entry) = session::entries().into_iter().find(|e| e.name == name) else {
        return fail(format!("no session named {name}"));
    };
    let socket = PathBuf::from(&entry.socket);
    let new_cmd = entry
        .new_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/new");
    if send_new_cmd {
        let mut data = new_cmd.as_bytes().to_vec();
        data.push(0x0d);
        if send_bytes_unwatched(&socket, data).is_err() {
            return fail(format!("session {name} did not answer the new command"));
        }
    }
    let spec = WaitSpec {
        idle_ms: Some(2000),
        patterns: entry
            .ready_regex
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default(),
        asking: false,
        gone: Vec::new(),
    };
    let timeout = Duration::from_secs(timeout_secs);
    let baseline = match wait_for(&socket, &spec, timeout, Duration::ZERO) {
        Ok(Outcome::Met(screen)) => screen,
        Ok(Outcome::Ended(..)) => {
            return fail(format!("session {name} ended before it was ready"));
        }
        Ok(Outcome::TimedOut(..)) => {
            return fail(format!(
                "session {name} did not become ready within {timeout_secs}s"
            ));
        }
        Err(_) => {
            return fail(format!(
                "session {name} did not answer while waiting to become ready"
            ));
        }
    };
    // The resume prompt is ONE single line: the agent reads line-by-line, so any
    // newline in the prompt would split it into separate submissions. Collapse every
    // CR/LF run in each piece to a single space and join the pieces with one space.
    let collapse = |text: &str| -> String {
        let mut out = String::with_capacity(text.len());
        let mut in_newlines = false;
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                if !in_newlines {
                    out.push(' ');
                    in_newlines = true;
                }
            } else {
                out.push(ch);
                in_newlines = false;
            }
        }
        out
    };
    let mut parts = vec!["You were renewed. Resume from your last checkpoint:".to_owned()];
    if let Some(log) = entry.resume_log.as_deref().filter(|s| !s.trim().is_empty())
        && let Ok(content) = fs::read_to_string(log)
    {
        let lines: Vec<&str> = content.lines().collect();
        let tail = &lines[lines.len().saturating_sub(5)..];
        parts.extend(tail.iter().map(|line| collapse(line)));
    }
    let brief_path = brief_override
        .filter(|s| !s.trim().is_empty())
        .or_else(|| entry.brief.as_deref().filter(|s| !s.trim().is_empty()));
    if let Some(brief) = brief_path
        && let Ok(content) = fs::read_to_string(brief)
    {
        let trimmed = content.trim();
        if trimmed.chars().count() > 2000 {
            parts.push(format!("read {brief} and continue"));
        } else if !trimmed.is_empty() {
            parts.push(collapse(trimmed));
        }
    }
    let prompt = parts.join(" ");
    debug_assert!(!prompt.contains('\n') && !prompt.contains('\r'));
    let typing = Typing {
        chunk: 50,
        pause: Duration::from_millis(150),
        enter_delay: Duration::from_millis(800),
    };
    if type_text(&socket, &prompt, &typing).is_err() {
        return fail(format!(
            "session {name} did not answer while the resume prompt was typed"
        ));
    }
    thread::sleep(typing.enter_delay);
    let _ = send_bytes(&socket, vec![0x0d]);
    let confirmed = |socket: &Path, baseline: &str, timeout: Duration| -> bool {
        let begun = Instant::now();
        loop {
            if let Ok(screen) = read_screen(socket)
                && screen != baseline
            {
                return true;
            }
            if begun.elapsed() >= timeout {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
    };
    if !confirmed(&socket, &baseline, timeout) {
        return fail(format!(
            "session {name} did not confirm rearm within {timeout_secs}s"
        ));
    }
    if !quiet {
        println!("renewed {name} (rearm confirmed)");
    }
    Ok(0)
}

/// `h1 recover -n NAME` / `h1 recover --all`: reopen a session whose host is gone but whose
/// registry record remains, then re-arm it with the renew machinery. Environment values are
/// never stored: the record holds names only and each value comes from the current
/// environment; a missing name fails the recovery listing the names only. A session whose
/// host still answers is refused, never touched.
pub(crate) fn recover(args: RecoverCmdArgs) -> Result<i32> {
    let entries = session::entries();
    let targets: Vec<session::Entry> = if args.all {
        entries
    } else {
        let name = args.name.as_deref().unwrap_or_default();
        match entries.into_iter().find(|entry| entry.name == name) {
            Some(entry) => vec![entry],
            None => {
                eprintln!("recover failed: no session record named {name}");
                return Ok(1);
            }
        }
    };
    if targets.is_empty() {
        eprintln!("recover failed: no session records to recover");
        return Ok(1);
    }
    let mut code = 0;
    for entry in &targets {
        if let Err(reason) = recover_one(entry, args.timeout) {
            eprintln!("recover failed: {reason}");
            code = 1;
        }
    }
    Ok(code)
}

fn recover_one(entry: &session::Entry, timeout_secs: u64) -> Result<(), String> {
    let name = &entry.name;
    let socket = PathBuf::from(&entry.socket);
    if request_with_timeout(
        &socket,
        json!({ "op": "screen" }),
        Duration::from_millis(1500),
    )
    .is_ok()
    {
        return Err(format!("session {name} is already running"));
    }
    // A killed host leaves its socket file behind and a new host cannot bind over it;
    // the liveness check above proved nothing is listening, so the file is stale.
    let _ = std::fs::remove_file(&socket);
    let missing: Vec<&str> = entry
        .env_names
        .iter()
        .filter(|var| env::var_os(var.as_str()).is_none())
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "session {name} needs environment variable(s) {} which are not set in the current environment (names only: values are never stored)",
            missing.join(", ")
        ));
    }
    let exe =
        env::current_exe().map_err(|error| format!("failed to resolve h1 executable: {error}"))?;
    let mut argv: Vec<OsString> = vec![
        "open".into(),
        "--detached".into(),
        "-n".into(),
        name.clone().into(),
        "-C".into(),
        entry.cols.to_string().into(),
        "-R".into(),
        entry.rows.to_string().into(),
        "--timeout".into(),
        timeout_secs.to_string().into(),
    ];
    if let Some(title) = &entry.title {
        argv.extend(["--title".into(), title.clone().into()]);
    }
    if let Some(cwd) = &entry.cwd {
        argv.extend(["--cwd".into(), cwd.clone().into()]);
    }
    for var in &entry.env_names {
        let value = env::var(var).map_err(|_| {
            format!("session {name} needs environment variable {var} which is not valid unicode in the current environment")
        })?;
        argv.extend(["--env".into(), format!("{var}={value}").into()]);
    }
    for (flag, value) in [
        ("--role", &entry.role),
        ("--parent", &entry.parent),
        ("--model", &entry.model),
        ("--brief", &entry.brief),
        ("--resume-log", &entry.resume_log),
        ("--new-cmd", &entry.new_cmd),
        ("--ready-regex", &entry.ready_regex),
    ] {
        if let Some(value) = value {
            argv.extend([flag.into(), value.clone().into()]);
        }
    }
    if entry.auto_rearm {
        argv.push("--auto-rearm".into());
    }
    argv.push("--".into());
    argv.extend(entry.command.iter().map(|word| word.clone().into()));
    let output = Command::new(&exe)
        .args(&argv)
        .output()
        .map_err(|error| format!("could not reopen session {name}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not reopen session {name}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if entry.brief.is_some() || entry.resume_log.is_some() {
        let code = renew_with(name, None, timeout_secs, true, false)
            .map_err(|error| format!("session {name} reopened but its re-arm failed: {error:#}"))?;
        if code != 0 {
            return Err(format!(
                "session {name} reopened but did not confirm re-arm"
            ));
        }
    }
    println!("recovered {name}");
    Ok(())
}

pub(crate) fn wait(args: WaitArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let spec = WaitSpec {
        idle_ms: args.idle_ms,
        patterns: args.patterns,
        asking: args.asking,
        gone: args.gone,
    };
    if spec.is_empty() {
        return Err(anyhow!(
            "wait needs a condition: --idle-ms, --for, --asking or --gone"
        ));
    }
    let outcome = wait_for(
        &socket,
        &spec,
        Duration::from_secs(args.timeout),
        Duration::ZERO,
    )?;
    Ok(finish(outcome, args.tail, args.quiet))
}

pub(crate) fn screen(args: ScreenArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    if args.json {
        let value = match request(&socket, json!({ "op": "screen_json", "spans": args.spans })) {
            Ok(value) => value,
            Err(error) if is_unknown_operation(&error) => {
                // An older host: lines and nothing else.
                let text = read_screen(&socket)?;
                let lines: Vec<&str> = text.lines().collect();
                json!({ "ok": true, "legacy": true, "rows": lines.len(), "lines": lines })
            }
            Err(error) => return Err(error),
        };
        println!("{value}");
        return Ok(0);
    }
    let text = read_screen(&socket)?;
    match (args.tail, args.compact) {
        (Some(count), _) => println!("{}", state::tail_lines(&text, count)),
        (None, true) => println!("{}", state::tail_lines(&text, usize::MAX)),
        (None, false) => println!("{text}"),
    }
    Ok(0)
}

pub(crate) fn human_duration(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// What a look at a host showed.
struct Look {
    status: Option<Value>,
    screen: String,
    quiet_ms: u64,
}

impl Look {
    fn running(&self) -> bool {
        self.status
            .as_ref()
            .is_none_or(|status| status.get("running").and_then(Value::as_bool) != Some(false))
    }

    fn state(&self, stalled_ms: u64) -> State {
        if self.running() {
            state::classify(&self.screen, self.quiet_ms, stalled_ms)
        } else {
            State::Gone
        }
    }
}

/// Tells how long a screen has been unchanged, for hosts that cannot say how long they have been quiet.
struct Quiet {
    last: String,
    changed: Instant,
}

impl Quiet {
    fn new() -> Self {
        Self {
            last: String::new(),
            changed: Instant::now(),
        }
    }

    fn observe(&mut self, screen: &str) -> u64 {
        if screen != self.last {
            self.last = screen.to_owned();
            self.changed = Instant::now();
        }
        self.changed.elapsed().as_millis() as u64
    }
}

fn look(socket: &Path, quiet: &mut Quiet) -> Result<Look> {
    let status = host_status(socket)?;
    let screen = read_screen(socket)?;
    let observed = quiet.observe(&screen);
    let quiet_ms = status
        .as_ref()
        .and_then(|status| status.get("quiet_ms").and_then(Value::as_u64))
        .unwrap_or(observed);
    Ok(Look {
        status,
        screen,
        quiet_ms,
    })
}

pub(crate) fn status(args: StatusArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let mut quiet = Quiet::new();
    let look = look(&socket, &mut quiet)
        .with_context(|| format!("no session answers on {}", socket.display()))?;
    let state = look.state(args.stalled_ms);
    if args.json {
        let mut value = look
            .status
            .clone()
            .unwrap_or_else(|| json!({ "ok": true, "legacy": true }));
        value["state"] = json!(state.name());
        value["quiet_ms"] = json!(look.quiet_ms);
        println!("{value}");
        return Ok(0);
    }
    let field = |key: &str| look.status.as_ref().and_then(|status| status.get(key));
    println!(
        "state:    {} (no output for {})",
        state.name(),
        human_duration(look.quiet_ms)
    );
    match &look.status {
        Some(status) => {
            if let Some(name) = status.get("name").and_then(Value::as_str) {
                println!("name:     {name}");
            }
            println!(
                "size:     {}x{}  cursor {},{}",
                field("cols").and_then(Value::as_u64).unwrap_or(0),
                field("rows").and_then(Value::as_u64).unwrap_or(0),
                field("cursor")
                    .and_then(|c| c.get(0))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                field("cursor")
                    .and_then(|c| c.get(1))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            println!(
                "host:     pid {}  up {}",
                field("pid").and_then(Value::as_u64).unwrap_or(0),
                human_duration(field("uptime_ms").and_then(Value::as_u64).unwrap_or(0))
            );
            if let Some(command) = field("command").and_then(Value::as_array) {
                let words: Vec<&str> = command.iter().filter_map(Value::as_str).collect();
                println!("program:  {}", words.join(" "));
            }
            if let Some(code) = field("exit_code").and_then(Value::as_i64) {
                println!("exited:   code {code}");
            }
        }
        None => println!(
            "note:     an older host: only the screen could be read (restart it for full status)"
        ),
    }
    Ok(0)
}

fn pad(text: &str, width: usize) -> String {
    let shortened: String = if text.chars().count() > width {
        text.chars()
            .take(width.saturating_sub(1))
            .chain(['…'])
            .collect()
    } else {
        text.to_owned()
    };
    format!("{shortened:<width$}")
}

pub(crate) fn list(args: ListArgs) -> Result<i32> {
    let entries = session::entries();
    let stalled_ms = args.stalled_ms;
    let probed: Vec<(session::Entry, &'static str)> = thread::scope(|scope| {
        let handles: Vec<_> = entries
            .into_iter()
            .map(|entry| {
                scope.spawn(move || {
                    let socket = PathBuf::from(&entry.socket);
                    let timeout = Duration::from_millis(1500);
                    let answer = request_with_timeout(&socket, json!({ "op": "screen" }), timeout);
                    let state = match &answer {
                        Ok(response) => {
                            let screen = response
                                .get("screen")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let quiet =
                                request_with_timeout(&socket, json!({ "op": "status" }), timeout)
                                    .ok()
                                    .and_then(|status| {
                                        status.get("quiet_ms").and_then(Value::as_u64)
                                    });
                            match quiet {
                                Some(quiet_ms) => {
                                    state::classify(screen, quiet_ms, stalled_ms).name()
                                }
                                None if state::is_asking(screen) => "asking",
                                None => "up",
                            }
                        }
                        Err(_) => "dead",
                    };
                    (entry, state)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect()
    });
    let mut rows = Vec::new();
    for (entry, state) in probed {
        // A dead host is hidden, never forgotten: its record is what `h1 recover` reopens from.
        if state == "dead" && !args.all {
            continue;
        }
        rows.push((entry, state));
    }
    if args.json {
        let items: Vec<Value> = rows
            .iter()
            .map(|(entry, state)| {
                let mut value = serde_json::to_value(entry).unwrap_or(Value::Null);
                value["state"] = json!(state);
                value
            })
            .collect();
        println!("{}", Value::Array(items));
        return Ok(0);
    }
    if rows.is_empty() {
        println!("no sessions are running (start one with `h1 open -n NAME -- command`)");
        return Ok(0);
    }
    if args.wide {
        println!(
            "{}{}{}{}{}{}PROGRAM",
            pad("NAME", 18),
            pad("STATE", 9),
            pad("ROLE", 12),
            pad("MODEL", 26),
            pad("PID", 8),
            pad("SIZE", 9),
        );
        for (entry, state) in rows {
            println!(
                "{}{}{}{}{}{}{}",
                pad(&entry.name, 18),
                pad(state, 9),
                pad(entry.role.as_deref().unwrap_or("-"), 12),
                pad(entry.model.as_deref().unwrap_or("-"), 26),
                pad(&entry.pid.to_string(), 8),
                pad(&format!("{}x{}", entry.cols, entry.rows), 9),
                pad(&entry.command.join(" "), 50),
            );
        }
        return Ok(0);
    }
    println!(
        "{}{}{}{}PROGRAM",
        pad("NAME", 16),
        pad("STATE", 9),
        pad("SIZE", 9),
        pad("PID", 8),
    );
    for (entry, state) in rows {
        println!(
            "{}{}{}{}{}",
            pad(&entry.name, 16),
            pad(state, 9),
            pad(&format!("{}x{}", entry.cols, entry.rows), 9),
            pad(&entry.pid.to_string(), 8),
            pad(&entry.command.join(" "), 60),
        );
    }
    Ok(0)
}

/// Ends the process tree that starts at `pid`. Used for hosts too old to understand `stop`.
fn kill_process_tree(pid: u32) -> Result<()> {
    #[cfg(windows)]
    let status = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output()?
        .status;
    #[cfg(not(windows))]
    let status = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("could not end process {pid}"))
    }
}

pub(crate) fn stop(args: StopArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let entry = session::entries()
        .into_iter()
        .find(|entry| Path::new(&entry.socket) == socket);

    // If this session is hosted by the shared daemon, ask the daemon to stop & reap it directly.
    if entry.as_ref().is_some_and(|e| e.daemon)
        && let Some(ref e) = entry
    {
        let _ = request_with_timeout(
            &session::daemon_socket(),
            json!({
                "op": "session_stop",
                "name": e.name,
                "force": args.force,
                "grace_ms": if args.force { 0 } else { 600 },
            }),
            Duration::from_secs(args.timeout.max(2)),
        );
    } else {
        let stop_req = json!({
            "op": "stop",
            "force": args.force,
            "grace_ms": if args.force { 0 } else { 600 },
        });
        match request_with_timeout(&socket, stop_req, Duration::from_secs(args.timeout.max(2))) {
            Ok(_) => {}
            Err(error) if is_unknown_operation(&error) => {
                // An older host: end it by its process id, which a named session recorded.
                let pid = entry.as_ref().map(|e| e.pid);
                match pid {
                    Some(pid) => kill_process_tree(pid)?,
                    None => {
                        return Err(anyhow!(
                            "this host is older than `stop` and was not started with --name, so it cannot be \
                             found; close its window or end its process"
                        ));
                    }
                }
            }
            Err(error) => {
                // A named session whose host is gone still has its record: stopping it drops that record.
                if let Some(name) = &args.connection.name
                    && entry.is_some()
                {
                    let _ = fs::remove_file(&socket);
                    session::forget(name);
                    println!("forgot {name}: no host was running");
                    return Ok(0);
                }
                return Err(error.context(format!("no session answers on {}", socket.display())));
            }
        }
    }

    let wait_window = if args.force {
        Duration::from_millis(800)
    } else {
        Duration::from_secs(args.timeout)
    };
    let deadline = Instant::now() + wait_window;
    while request_with_timeout(
        &socket,
        json!({ "op": "screen" }),
        Duration::from_millis(200),
    )
    .is_ok()
    {
        if Instant::now() >= deadline {
            // Escalate cleanly: never leave `"still answering after 5 s"` orphans!
            let _ = request_with_timeout(
                &socket,
                json!({ "op": "stop", "force": true, "grace_ms": 0 }),
                Duration::from_millis(500),
            );
            if let Some(ref e) = entry {
                if let Some(cpid) = e.child_pid {
                    #[cfg(unix)]
                    control::signal_process_group(cpid, libc::SIGKILL);
                    #[cfg(windows)]
                    control::kill_pid_tree_force(cpid);
                }
                if !e.daemon && e.pid > 0 {
                    #[cfg(unix)]
                    control::signal_process_group(e.pid, libc::SIGKILL);
                    #[cfg(windows)]
                    control::kill_pid_tree_force(e.pid);
                }
            }
            let reap_deadline = Instant::now() + Duration::from_millis(1200);
            while Instant::now() < reap_deadline {
                let child_dead = entry
                    .as_ref()
                    .and_then(|e| e.child_pid)
                    .is_none_or(control::process_is_dead);
                let host_dead = entry
                    .as_ref()
                    .is_none_or(|e| e.daemon || control::process_is_dead(e.pid));
                if child_dead && host_dead {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            let _ = fs::remove_file(&socket);
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }

    // Verify child PID/PGID dead (including zombies) and clean stale socket/registry.
    if let Some(ref e) = entry {
        if let Some(cpid) = e.child_pid
            && !control::process_is_dead(cpid)
        {
            #[cfg(unix)]
            control::signal_process_group(cpid, libc::SIGKILL);
            #[cfg(windows)]
            control::kill_pid_tree_force(cpid);
        }
        let _ = fs::remove_file(&socket);
    }
    if let Some(name) = &args.connection.name {
        session::forget(name);
    }
    println!(
        "stopped {}",
        args.connection
            .name
            .as_deref()
            .map_or_else(|| socket.display().to_string(), str::to_owned)
    );
    if let Some(name) = &args.connection.name {
        let released =
            crate::resources::release(&crate::session::session_dir(), Some(name.as_str()))
                .map_err(|e| {
                    anyhow::anyhow!("stopped {name}, but releasing its resources failed: {e}")
                })?;
        for (record, reason) in &released.kept {
            eprintln!(
                "kept {} {} run={} ({reason})",
                record.kind.as_str(),
                record.value,
                record.run
            );
        }
    }
    Ok(0)
}

fn emit(args: &WatchArgs, state: State, look: &Look, begun: Instant) {
    let tail = state::tail_lines(
        &look.screen,
        if args.tail == 0 {
            usize::MAX
        } else {
            args.tail
        },
    );
    if args.json {
        println!(
            "{}",
            json!({
                "state": state.name(), "quiet_ms": look.quiet_ms, "at_ms": now_ms() as u64,
                "after_ms": begun.elapsed().as_millis() as u64, "screen_tail": tail,
            })
        );
        return;
    }
    let seconds = begun.elapsed().as_secs();
    println!(
        "[+{:02}:{:02}] {} (no output for {})",
        seconds / 60,
        seconds % 60,
        state.name(),
        human_duration(look.quiet_ms)
    );
    for line in tail.lines() {
        println!("    {line}");
    }
}

/// Whether `watch --rearm` should re-arm now: the watch flag is on, the session's registry entry
/// allows auto re-arm, this stall episode has not already been re-armed, and the session has just
/// transitioned into `Stalled` (it was not stalled at the previous look).
pub(crate) fn should_rearm(
    previous: Option<crate::state::State>,
    next: crate::state::State,
    entry_auto_rearm: bool,
    already_fired: bool,
    flag_on: bool,
) -> bool {
    flag_on
        && entry_auto_rearm
        && !already_fired
        && next == crate::state::State::Stalled
        && previous != Some(crate::state::State::Stalled)
}

/// Prints an event each time a session starts asking, stalls, or ends, and stays silent while it is
/// busy. A session that ends its turn with a question in plain words is `stalled`, not `asking`:
/// only a quiet screen tells, which is why this looks at output and not at the words.
pub(crate) fn watch(args: WatchArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let wanted: HashSet<String> = args
        .only
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    for state in &wanted {
        if !["working", "asking", "stalled", "gone"].contains(&state.as_str()) {
            return Err(anyhow!(
                "unknown state {state:?}; choose from working, asking, stalled, gone"
            ));
        }
    }
    let begun = Instant::now();
    let mut quiet = Quiet::new();
    // The last asking or stalled screen that was reported, so that it is reported once however often the
    // program redraws a clock or a usage meter in between (which flips the state to working and back).
    let mut reported: Option<(State, u64)> = None;
    let mut previous_state: Option<State> = None;
    // Whether the current stall episode has already been re-armed (`watch --rearm` only).
    let mut rearm_fired = false;
    // Open a push `event_subscribe` wakeup stream so `watch` reacts in milliseconds on state
    // changes instead of waiting a full polling interval (falls back cleanly on legacy hosts).
    let (push_tx, push_rx) = mpsc::channel::<()>();
    {
        let push_socket = socket.clone();
        thread::spawn(move || {
            let Ok(stream) = ipc::connect(&push_socket) else {
                return;
            };
            let req = crate::wire::Request::EventSubscribe {
                kinds: Vec::new(),
                replay: false,
            };
            let Ok(mut msg) = serde_json::to_vec(&req) else {
                return;
            };
            msg.push(b'\n');
            if (&stream).write_all(&msg).is_err() || (&stream).flush().is_err() {
                return;
            }
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                if push_tx.send(()).is_err() {
                    break;
                }
                line.clear();
            }
        });
    }
    loop {
        let (state, look) = match look(&socket, &mut quiet) {
            Ok(look) => (look.state(args.stalled_ms), look),
            Err(_) => (
                State::Gone,
                Look {
                    status: None,
                    screen: String::new(),
                    quiet_ms: 0,
                },
            ),
        };
        let signature = screen_signature(&look.screen);
        let mut report = false;
        match state {
            State::Asking | State::Stalled => {
                // A new dialog or a new final screen is a new event even in the same state.
                if reported != Some((state, signature)) {
                    reported = Some((state, signature));
                    report = wanted.contains(state.name());
                }
            }
            State::Working => {
                // Real new output (not just changing digits) makes the next stall a new event.
                if reported.is_some_and(|(_, last)| last != signature) {
                    reported = None;
                }
                report = previous_state != Some(State::Working) && wanted.contains("working");
            }
            State::Gone => {
                if wanted.contains("gone") {
                    emit(&args, state, &look, begun);
                }
                return Ok(0);
            }
        }
        let rearm_entry = if args.rearm && state == State::Stalled {
            session::entries()
                .into_iter()
                .find(|entry| Path::new(&entry.socket) == socket)
        } else {
            None
        };
        let do_rearm = should_rearm(
            previous_state,
            state,
            rearm_entry.as_ref().is_some_and(|entry| entry.auto_rearm),
            rearm_fired,
            args.rearm,
        );
        if state != State::Stalled {
            rearm_fired = false;
        }
        previous_state = Some(state);
        if report {
            emit(&args, state, &look, begun);
        }
        if do_rearm {
            rearm_fired = true;
            if let Some(entry) = &rearm_entry {
                let name = &entry.name;
                match auto_rearm(name) {
                    Ok(0) => println!("rearm {name}: ok"),
                    Ok(code) => println!("rearm {name}: failed with exit {code}"),
                    Err(error) => println!("rearm {name}: {error}"),
                }
            }
        }
        if report && args.once {
            return Ok(0);
        }
        // Wake immediately on any push event, or fall back to interval timer for quiet_ms thresholds.
        let wait_dur = Duration::from_millis(args.interval_ms.max(50));
        let _ = push_rx.recv_timeout(wait_dur);
        while push_rx.try_recv().is_ok() {}
    }
}

/// Identifies what a screen says, ignoring digits: a clock, a countdown or a usage meter that keeps
/// ticking in an idle program must not make the same screen look new.
fn screen_signature(screen: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let tail: String = state::tail_lines(screen, state::ASKING_WINDOW)
        .chars()
        .map(|character| {
            if character.is_ascii_digit() {
                '#'
            } else {
                character
            }
        })
        .collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    tail.hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn open(args: OpenArgs) -> Result<i32> {
    let name = args
        .name
        .clone()
        .unwrap_or_else(|| format!("lab-{}", std::process::id()));
    session::validate_name(&name)?;
    let socket = session::socket_for(&name)?;
    prepare_socket_parent(&socket)?;
    if request(&socket, json!({ "op": "screen" })).is_ok() {
        return Err(anyhow!(
            "a session named {name:?} is already running; stop it or pick another name"
        ));
    }
    let exe = env::current_exe().context("failed to resolve h1 executable")?;
    let title = args.title.clone().unwrap_or_else(|| format!("h1: {name}"));
    let window_here = cfg!(windows) && !args.detached;

    // If a persistent per-node `h1 daemon` is running (and we don't need a Windows host console),
    // host this session directly inside the daemon for Rex-grade persistence and zero extra daemons.
    if !window_here && env::var_os("H1_NO_DAEMON").is_none() && daemon::is_running() {
        if let Some(cwd) = &args.cwd
            && !cwd.is_dir()
        {
            anyhow::bail!("working directory {} does not exist", cwd.display());
        }
        let parent = args
            .graph
            .parent
            .clone()
            .or_else(|| env::var("H1_SELF").ok())
            .filter(|p| !p.is_empty() && p != &name);
        let req = daemon::OpenSessionRequest {
            name: name.clone(),
            command: args
                .command
                .iter()
                .map(|w| w.to_string_lossy().into_owned())
                .collect(),
            cwd: args
                .cwd
                .clone()
                .or_else(|| env::current_dir().ok())
                .map(|p| p.display().to_string()),
            title: Some(title),
            cols: args.cols,
            rows: args.rows,
            env: args.env.clone(),
            record: args.record.as_ref().map(|p| p.display().to_string()),
            role: args.graph.role.clone(),
            parent,
            model: args.graph.model.clone(),
            brief: args.renew.brief.clone(),
            resume_log: args.renew.resume_log.clone(),
            new_cmd: args.renew.new_cmd.clone(),
            ready_regex: args.renew.ready_regex.clone(),
            auto_rearm: args.renew.auto_rearm,
            guard: None,
        };
        let resp = daemon::open_session_via_daemon(&req)?;
        #[cfg(not(windows))]
        if !args.detached
            && let Err(error) = open_attach_terminal(&socket, args.terminal.as_deref())
        {
            let _ = request_with_timeout(
                &session::daemon_socket(),
                json!({ "op": "session_stop", "name": name, "force": true }),
                Duration::from_secs(2),
            );
            return Err(error);
        }
        if args.json {
            println!(
                "{}",
                json!({
                    "name": name,
                    "socket": socket,
                    "pid": resp["pid"],
                    "child_pid": resp["child_pid"],
                    "daemon": true,
                    "window": !args.detached
                })
            );
        } else {
            println!(
                "opened {name} (daemon-hosted, socket {}; reach it with -n {name})",
                socket.display()
            );
        }
        return Ok(0);
    }

    let mut host: Vec<OsString> = vec![
        "host".into(),
        "--name".into(),
        name.clone().into(),
        "-C".into(),
        args.cols.to_string().into(),
        "-R".into(),
        args.rows.to_string().into(),
        "--title".into(),
        title.into(),
    ];
    if let Some(cwd) = &args.cwd {
        // The PTY layer quietly starts in the home directory when the cwd is missing; refuse instead.
        if !cwd.is_dir() {
            anyhow::bail!("working directory {} does not exist", cwd.display());
        }
        host.extend(["--cwd".into(), cwd.clone().into_os_string()]);
    }
    for (variable, value) in &args.env {
        host.extend(["--env".into(), format!("{variable}={value}").into()]);
    }
    if let Some(record) = &args.record {
        host.extend(["-r".into(), record.clone().into_os_string()]);
    }
    if args.renew.auto_rearm {
        host.push("--auto-rearm".into());
    }
    for (flag, value) in [
        ("--role", &args.graph.role),
        ("--parent", &args.graph.parent),
        ("--model", &args.graph.model),
        ("--brief", &args.renew.brief),
        ("--resume-log", &args.renew.resume_log),
        ("--new-cmd", &args.renew.new_cmd),
        ("--ready-regex", &args.renew.ready_regex),
    ] {
        if let Some(value) = value {
            host.extend([flag.into(), value.clone().into()]);
        }
    }
    if window_here {
        // The window is the host's own console: the person types into it and sees it directly.
        host.extend(["--stdio".into(), "--fit-window".into()]);
        if args.quick_edit {
            host.push("--quick-edit".into());
        }
    }
    host.push("--".into());
    host.extend(args.command.iter().cloned());

    let mut command = Command::new(&exe);
    command.args(&host);
    // Whoever reads this command's output must not be kept waiting by the host that outlives it.
    conpty::stop_inheriting_std_handles();
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(if window_here {
            CREATE_NEW_CONSOLE
        } else {
            CREATE_NO_WINDOW
        });
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().context("failed to start the host")?;

    let deadline = Instant::now() + Duration::from_secs(args.timeout);
    loop {
        if request(&socket, json!({ "op": "screen" })).is_ok() {
            break;
        }
        if let Some(status) = child.try_wait()? {
            return Err(anyhow!(
                "the host ended before it was ready ({status}); run the same command with `h1 host` to see why"
            ));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(anyhow!(
                "the session {name:?} did not answer within {} s",
                args.timeout
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
    #[cfg(not(windows))]
    if !args.detached
        && let Err(error) = open_attach_terminal(&socket, args.terminal.as_deref())
    {
        let _ = request_with_timeout(&socket, json!({ "op": "stop" }), Duration::from_secs(2));
        let _ = child.kill();
        session::forget(&name);
        return Err(error);
    }
    if args.json {
        println!(
            "{}",
            json!({ "name": name, "socket": socket, "pid": child.id(), "window": !args.detached })
        );
    } else {
        println!(
            "opened {name} (socket {}; reach it with -n {name})",
            socket.display()
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_helpers() {
        {
            let plain = TypingArgs::default().resolve();
            assert_eq!(plain.chunk, 0);
            assert!(plain.enter_delay.is_zero());
            let paced = TypingArgs {
                paced: true,
                ..Default::default()
            }
            .resolve();
            assert_eq!(
                (paced.chunk, paced.pause, paced.enter_delay),
                (50, Duration::from_millis(150), Duration::from_millis(800))
            );
            let custom = TypingArgs {
                paced: true,
                chunk: Some(10),
                pause_ms: Some(5),
                enter_delay_ms: Some(0),
            }
            .resolve();
            assert_eq!(
                (custom.chunk, custom.pause, custom.enter_delay),
                (10, Duration::from_millis(5), Duration::ZERO)
            );
        }
        {
            assert_eq!(human_duration(900), "0s");
            assert_eq!(human_duration(12_300), "12s");
            assert_eq!(human_duration(125_000), "2m 5s");
            assert_eq!(human_duration(3_900_000), "1h 5m");
        }
        {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("brief.txt");
            fs::write(&path, "line one\r\nline two\r\n\r\n").unwrap();
            assert_eq!(
                text_argument("ignored", &Some(path)).unwrap(),
                "line one\r\nline two"
            );
            assert_eq!(text_argument("typed", &None).unwrap(), "typed");
            assert!(text_argument("", &Some(directory.path().join("missing.txt"))).is_err());
        }
        {
            let idle = "report done\nusage 12%  resets in 3h17\n";
            let later = "report done\nusage 13%  resets in 3h16\n";
            assert_eq!(screen_signature(idle), screen_signature(later));
            assert_ne!(
                screen_signature(idle),
                screen_signature("a new report\nusage 12%  resets in 3h17\n")
            );
            assert_ne!(screen_signature(idle), screen_signature(""));
        }
        {
            assert_eq!(pad("abc", 5), "abc  ");
            assert_eq!(pad("abcdefgh", 5), "abcd…");
        }
        {
            let mut quiet = Quiet::new();
            quiet.observe("a");
            thread::sleep(Duration::from_millis(30));
            assert!(quiet.observe("a") >= 25);
            assert!(quiet.observe("b") < 25);
        }
        {
            // Working -> Stalled, entry allows it, not yet fired, flag on: fire.
            assert!(should_rearm(
                Some(State::Working),
                State::Stalled,
                true,
                false,
                true
            ));
            // Asking -> Stalled is also a fresh stall.
            assert!(should_rearm(
                Some(State::Asking),
                State::Stalled,
                true,
                false,
                true
            ));
            // Still stalled and already fired for this episode: do not fire again.
            assert!(!should_rearm(
                Some(State::Stalled),
                State::Stalled,
                true,
                true,
                true
            ));
            // Entry without auto_rearm: never fire.
            assert!(!should_rearm(
                Some(State::Working),
                State::Stalled,
                false,
                false,
                true
            ));
            // Without --rearm: never fire.
            assert!(!should_rearm(
                Some(State::Working),
                State::Stalled,
                true,
                false,
                false
            ));
        }
    }
}
