//! The H1 daemon's local API. The app is only a client: the daemon runs, and
//! keeps running, without it.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One deadline for a whole daemon request: connect, write and reply.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long `h1 canvas --print` may take to say where the daemon is.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest reply accepted from the daemon.
const MAX_REPLY: usize = 16 * 1024 * 1024;

fn io_err(e: std::io::Error) -> String {
    if matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ) {
        "daemon request timed out".to_owned()
    } else {
        e.to_string()
    }
}

/// Why a request failed: whether its bytes may have reached the daemon
/// decides whether sending it again could deliver it twice.
enum PostError {
    /// Nothing was written: no connection, or no address to connect to.
    Undelivered(String),
    /// The request was written, so the daemon may already have acted on it.
    Delivered(String),
}

impl PostError {
    fn message(self) -> String {
        match self {
            PostError::Undelivered(message) | PostError::Delivered(message) => message,
        }
    }

    /// Only an undelivered request, or one that only reads, may go again.
    fn may_resend(&self, path: &str) -> bool {
        matches!(self, PostError::Undelivered(_)) || path == "state"
    }
}

#[derive(Clone)]
pub struct Daemon {
    pub h1: String,
    pub scope: PathBuf,
    /// `host:port` and token, asked of `h1 canvas --print`.
    address: Option<(String, String)>,
    chat: crate::chat::Chat,
}

#[derive(Clone)]
pub struct Run {
    pub text: String,
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub bold: bool,
}

pub type Screen = Arc<Vec<Vec<Run>>>;

#[derive(Clone)]
pub struct Pane {
    pub id: u64,
    pub name: String,
    pub cols: usize,
    pub rows: usize,
    pub exit: Option<i64>,
    pub note: String,
    pub rev: u64,
    pub quiet: u64,
    pub age: u64,
    pub pid: u64,
    pub command: String,
    pub screen: Screen,
    /// Columns and rows that hold something: the box is only this big.
    pub used: (usize, usize),
}

impl Pane {
    pub fn status(&self) -> (&'static str, u32) {
        if self.note.starts_with("KIA") {
            ("lost", 0xd86a6a)
        } else if self.note.starts_with("done") || self.exit == Some(0) {
            ("done", 0x8a8a8a)
        } else if self.exit.is_some() {
            ("failed", 0xd86a6a)
        } else if self.quiet > 120 {
            ("quiet", 0xc9a04a)
        } else {
            ("running", 0x6fbf73)
        }
    }
}

#[derive(Clone)]
pub struct Step {
    pub role: String,
    pub task: String,
}

#[derive(Clone)]
pub struct Section {
    pub name: String,
    pub note: String,
    /// The agents that work this section, one after another.
    pub steps: Vec<Step>,
}

#[derive(Clone)]
pub struct Plan {
    pub name: String,
    pub note: String,
    pub sections: Vec<Section>,
}

pub struct State {
    pub scope: String,
    pub panes: Vec<Pane>,
    pub plan: Option<Plan>,
    /// The daemon's account of its run, or null: what the graph is drawn from.
    pub run: Value,
    pub chat: crate::chat::Chat,
}

fn word(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

fn colour(v: &Value) -> Option<u32> {
    u32::from_str_radix(v.as_str()?.strip_prefix('#')?, 16).ok()
}

fn extent(screen: &[Vec<Run>]) -> (usize, usize) {
    let (mut cols, mut rows) = (0, 0);
    for (row, runs) in screen.iter().enumerate() {
        let (mut col, mut last) = (0, 0);
        for run in runs {
            // Rules drawn across the whole width do not make a box wider.
            let said = run.text.trim_end_matches(|c: char| {
                c.is_whitespace() || ('\u{2500}'..='\u{257f}').contains(&c)
            });
            if !said.is_empty() {
                last = col + said.chars().count();
            }
            col += run.text.chars().count();
        }
        if last > 0 {
            cols = cols.max(last);
            rows = row + 1;
        }
    }
    (cols, rows)
}

fn screen(v: &Value) -> Option<Screen> {
    let rows = v.as_array()?;
    let run = |r: &Value| Run {
        text: word(&r["t"]),
        fg: colour(&r["f"]),
        bg: colour(&r["b"]),
        bold: r["bold"].as_bool().unwrap_or(false),
    };
    Some(Arc::new(
        rows.iter()
            .map(|row| {
                row.as_array()
                    .map(|runs| runs.iter().map(run).collect())
                    .unwrap_or_default()
            })
            .collect(),
    ))
}

fn plan(fronts: &Value) -> Option<Plan> {
    let front = fronts.as_array()?.first()?;
    let steps = |s: &Value| {
        let list = s["steps"].as_array().cloned().unwrap_or_default();
        list.iter()
            .map(|a| Step {
                role: word(&a["role"]),
                task: word(&a["task"]),
            })
            .collect()
    };
    let sections = front["sections"].as_array().cloned().unwrap_or_default();
    Some(Plan {
        name: word(&front["name"]),
        note: word(&front["note"]),
        sections: sections
            .iter()
            .map(|s| Section {
                name: word(&s["name"]),
                note: word(&s["note"]),
                steps: steps(s),
            })
            .collect(),
    })
}

/// The terminals of a `state` answer. Screens already held at the same
/// revision are kept.
pub fn panes(v: &Value, old: &[Pane]) -> Vec<Pane> {
    let list = v["panes"].as_array().cloned().unwrap_or_default();
    list.iter()
        .map(|p| {
            let (id, cols, rows) = (
                number(&p["id"]),
                number(&p["cols"]) as usize,
                number(&p["rows"]) as usize,
            );
            let before = old.iter().find(|o| o.id == id);
            let fresh = screen(&p["screen"]);
            let same_size = before.is_some_and(|o| (o.cols, o.rows) == (cols, rows));
            let used = match (&fresh, before) {
                // Grows with what is shown; shrinks only on a resize.
                (Some(s), Some(o)) if same_size => {
                    let now = extent(s);
                    (now.0.max(o.used.0), now.1.max(o.used.1))
                }
                (Some(s), _) => extent(s),
                (None, Some(o)) => o.used,
                (None, None) => (0, 0),
            };
            Pane {
                id,
                name: word(&p["name"]),
                cols,
                rows,
                exit: p["exit"].as_i64(),
                note: word(&p["note"]),
                rev: if fresh.is_some() {
                    number(&p["rev"])
                } else {
                    before.map_or(0, |o| o.rev)
                },
                quiet: number(&p["quiet"]),
                age: number(&p["age"]),
                pid: number(&p["pid"]),
                command: word(&p["command"]),
                screen: fresh
                    .or_else(|| before.map(|o| o.screen.clone()))
                    .unwrap_or_default(),
                used,
            }
        })
        .collect()
}

/// Run one h1 command in a run's folder and give what it printed, stdout
/// then stderr, killing it if it hangs. The app may itself have been started
/// from a unit, whose variables must not steer the command elsewhere.
pub fn output(
    h1: &str,
    scope: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut child = Command::new(h1)
        .args(args)
        .current_dir(scope)
        .env_remove("H1_UNIT")
        .env_remove("H1_SCOPE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {h1}: {e}"))?;
    // Read both pipes while waiting, so a chatty child cannot block on
    // a full pipe and look hung.
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("cannot run {h1}"));
    };
    let out_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let err_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                // The readers end on their own once the pipes close.
                return Err(format!("{h1} {} timed out", args.join(" ")));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot run {h1}: {e}"));
            }
        }
    }
    Ok((
        out_reader.join().unwrap_or_default(),
        err_reader.join().unwrap_or_default(),
    ))
}

impl Daemon {
    pub fn new(h1: String, scope: PathBuf) -> Daemon {
        Daemon {
            h1,
            scope,
            address: None,
            chat: Default::default(),
        }
    }

    /// A daemon already running at a known address.
    pub fn at(scope: PathBuf, host: String, token: String) -> Daemon {
        Daemon {
            address: Some((host, token)),
            ..Daemon::new("h1".to_owned(), scope)
        }
    }

    /// One request to the address held, never starting a daemon.
    pub fn ask(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.post(path, body).map_err(PostError::message)
    }

    fn connect(&mut self) -> Result<(), String> {
        self.connect_within(CONNECT_TIMEOUT)
    }

    /// Ask `h1 canvas --print` where the daemon is, killing it if it hangs.
    fn connect_within(&mut self, timeout: Duration) -> Result<(), String> {
        let (stdout, stderr) = output(&self.h1, &self.scope, &["canvas", "--print"], timeout)?;
        let text = String::from_utf8_lossy(&stdout);
        let url = text
            .split_whitespace()
            .find_map(|w| w.strip_prefix("http://"))
            .ok_or_else(|| format!("no daemon: {}", String::from_utf8_lossy(&stderr).trim()))?;
        let (host, token) = url.split_once("/#t=").ok_or("unreadable daemon address")?;
        self.address = Some((host.to_owned(), token.to_owned()));
        Ok(())
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value, PostError> {
        self.post_within(path, body, REQUEST_TIMEOUT, MAX_REPLY)
    }

    fn post_within(
        &self,
        path: &str,
        body: &Value,
        timeout: Duration,
        cap: usize,
    ) -> Result<Value, PostError> {
        let (host, token) = self
            .address
            .as_ref()
            .ok_or_else(|| PostError::Undelivered("not connected".to_owned()))?;
        let body = body.to_string();
        let deadline = Instant::now() + timeout;
        let remaining = || {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .ok_or_else(|| "daemon request timed out".to_owned())
        };
        let addr = match host.parse::<std::net::SocketAddr>() {
            Ok(addr) => addr,
            Err(_) => host
                .to_socket_addrs()
                .map_err(|e| PostError::Undelivered(io_err(e)))?
                .next()
                .ok_or_else(|| PostError::Undelivered("unreadable daemon address".to_owned()))?,
        };
        // Until the request is written, a failure delivered nothing.
        let mut stream =
            TcpStream::connect_timeout(&addr, remaining().map_err(PostError::Undelivered)?)
                .map_err(|e| PostError::Undelivered(io_err(e)))?;
        stream
            .set_write_timeout(Some(remaining().map_err(PostError::Undelivered)?))
            .map_err(|e| PostError::Undelivered(io_err(e)))?;
        // HTTP/1.0: the answer comes whole, never in chunks.
        let request = format!(
            "POST /v1/{path} HTTP/1.0\r\nHost: {host}\r\nx-h1-token: {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        // A failed write may still have delivered part of the request.
        stream
            .write_all(request.as_bytes())
            .map_err(|e| PostError::Delivered(io_err(e)))?;
        let mut reply = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            stream
                .set_read_timeout(Some(remaining().map_err(PostError::Delivered)?))
                .map_err(|e| PostError::Delivered(io_err(e)))?;
            let read = stream
                .read(&mut chunk)
                .map_err(|e| PostError::Delivered(io_err(e)))?;
            if read == 0 {
                break;
            }
            if reply.len() + read > cap {
                return Err(PostError::Delivered(format!(
                    "daemon reply over {cap} bytes"
                )));
            }
            reply.extend_from_slice(&chunk[..read]);
        }
        let split = reply
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| PostError::Delivered("short answer from the daemon".to_owned()))?;
        let head = String::from_utf8_lossy(&reply[..split]);
        if !head
            .split_whitespace()
            .nth(1)
            .is_some_and(|code| code == "200")
        {
            return Err(PostError::Delivered(
                head.lines().next().unwrap_or("request refused").to_owned(),
            ));
        }
        serde_json::from_slice(&reply[split + 4..]).map_err(|e| PostError::Delivered(e.to_string()))
    }

    /// One request, looking the daemon up again if it moved. A request the
    /// daemon may already have taken is never sent a second time.
    pub fn call(&mut self, path: &str, body: &Value) -> Result<Value, String> {
        if self.address.is_none() {
            self.connect()?;
        }
        match self.post(path, body) {
            Ok(value) => Ok(value),
            Err(error) if error.may_resend(path) => {
                self.connect()?;
                self.post(path, body).map_err(PostError::message)
            }
            Err(error) => Err(error.message()),
        }
    }

    /// Everything on show. Screens already held at the same revision are kept.
    pub fn state(&mut self, old: &[Pane]) -> Result<State, String> {
        let known: HashMap<String, u64> = old.iter().map(|p| (p.id.to_string(), p.rev)).collect();
        let v = self.call(
            "state",
            &json!({ "known": known, "screens": true, "since": 0 }),
        )?;
        let panes = panes(&v, old);
        Ok(State {
            scope: word(&v["scope"]),
            panes,
            plan: plan(&v["fronts"]),
            run: v["run"].clone(),
            chat: {
                self.chat.read(&self.scope);
                self.chat.clone()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn daemon(listener: &TcpListener) -> Daemon {
        Daemon::at(
            PathBuf::from("."),
            listener.local_addr().unwrap().to_string(),
            "token".to_owned(),
        )
    }

    /// A fake `h1` in a fresh folder: the folder, and the program to run.
    /// The program is `sh`, which reads the script `canvas` from the folder:
    /// running a file only just written can fail with "text file busy".
    fn fake_h1(name: &str, body: &str) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("h1-app-net-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("canvas"), format!("{body}\n")).unwrap();
        (dir, "sh".to_owned())
    }

    #[test]
    fn silent_server_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = daemon(&listener);
        thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_secs(2));
        });
        let started = Instant::now();
        let err = daemon
            .post_within("state", &json!({}), Duration::from_millis(200), MAX_REPLY)
            .unwrap_err()
            .message();
        assert!(started.elapsed() < Duration::from_secs(2), "{err}");
    }

    #[test]
    fn oversized_reply_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = daemon(&listener);
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
            }
            let _ = stream.write_all(&vec![b'x'; 64 * 1024]);
        });
        let started = Instant::now();
        let err = daemon
            .post_within("state", &json!({}), Duration::from_secs(2), 1024)
            .unwrap_err()
            .message();
        assert!(err.contains("over 1024 bytes"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2), "{err}");
    }

    #[test]
    fn resend_only_when_undelivered_or_reading_state() {
        assert!(PostError::Undelivered("x".to_owned()).may_resend("send"));
        assert!(PostError::Delivered("x".to_owned()).may_resend("state"));
        assert!(!PostError::Delivered("x".to_owned()).may_resend("send"));
    }

    #[test]
    fn a_send_the_daemon_read_is_not_sent_again() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let received = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let received = Arc::clone(&received);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            let mut request = Vec::new();
                            let mut chunk = [0u8; 1024];
                            while !request.windows(5).any(|w| w == b"hello") {
                                match stream.read(&mut chunk) {
                                    Ok(0) | Err(_) => break,
                                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                                }
                            }
                            if request.windows(5).any(|w| w == b"hello") {
                                received.fetch_add(1, Ordering::SeqCst);
                            }
                            // Close without answering: the send was taken,
                            // but no reply comes back.
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        // If call() looked the daemon up again, this script would point it
        // back at the same server, so a second send would be counted.
        let dir = std::env::temp_dir().join(format!("h1-app-net-send-once-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("h1");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho 'http://{addr}/#t=token'\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut daemon = Daemon::at(dir.clone(), addr.to_string(), "token".to_owned());
        daemon.h1 = script.to_string_lossy().into_owned();

        let err = daemon
            .call("send", &json!({ "text": "hello" }))
            .unwrap_err();
        thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(received.load(Ordering::SeqCst), 1, "{err}");
    }

    #[test]
    fn connect_reads_the_daemon_address() {
        let (dir, script) = fake_h1("connect", "echo 'http://127.0.0.1:1234/#t=token'");
        let mut daemon = Daemon::new(script, dir.clone());
        daemon.connect_within(Duration::from_secs(2)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            daemon.address,
            Some(("127.0.0.1:1234".to_owned(), "token".to_owned()))
        );
    }

    #[test]
    fn a_hung_canvas_print_is_killed() {
        let (dir, script) = fake_h1("connect-timeout", "exec sleep 5");
        let mut daemon = Daemon::new(script, dir.clone());
        let started = Instant::now();
        let err = daemon
            .connect_within(Duration::from_millis(200))
            .unwrap_err();
        let elapsed = started.elapsed();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(err.contains("timed out"), "{err}");
        assert!(elapsed < Duration::from_secs(2), "{err}");
        assert!(daemon.address.is_none());
    }
}
