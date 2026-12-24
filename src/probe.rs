//! Health and done checks. The slow ones run on their own thread.

use crate::env::Vars;
use crate::plan::Check;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

pub const LIMIT: Duration = Duration::from_secs(10);
/// A done check may build and test a project.
pub const DONE_LIMIT: Duration = Duration::from_secs(600);

/// A check's verdict and the last lines it printed.
pub struct Outcome {
    pub ok: bool,
    pub tail: String,
}

impl Outcome {
    fn quiet(ok: bool) -> Outcome {
        Outcome {
            ok,
            tail: String::new(),
        }
    }
}

/// At most the last 20 lines and 2000 characters of `text`.
fn tail_of(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(20)..].join("\n");
    let count = tail.chars().count();
    if count <= 2000 {
        tail
    } else {
        tail.chars().skip(count - 2000).collect()
    }
}

/// Drain a pipe on its own thread, keeping only its last bytes, so a
/// chatty check neither blocks on a full pipe nor fills memory.
fn drain<R: Read + Send + 'static>(mut from: R) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut kept: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    kept.extend_from_slice(&buf[..n]);
                    if kept.len() > 32768 {
                        let excess = kept.len() - 32768;
                        kept.drain(..excess);
                    }
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&kept).into_owned());
    });
    rx
}

fn connect(host: &str) -> Option<TcpStream> {
    let addr = host.to_socket_addrs().ok()?.next()?;
    TcpStream::connect_timeout(&addr, Duration::from_secs(1)).ok()
}

/// The address a network check talks to.
pub fn address(check: &Check) -> Option<String> {
    match check {
        Check::Tcp(port) => Some(format!("127.0.0.1:{port}")),
        Check::Http(url) => {
            let host = url.strip_prefix("http://")?.split('/').next()?;
            Some(if host.contains(':') {
                host.to_owned()
            } else {
                format!("{host}:80")
            })
        }
        _ => None,
    }
}

pub fn listening(check: &Check) -> bool {
    address(check).is_some_and(|a| connect(&a).is_some())
}

fn http_ok(url: &str, host: &str) -> Option<bool> {
    let rest = url.strip_prefix("http://")?;
    let path = rest.find('/').map_or("/", |i| &rest[i..]);
    let mut s = connect(host)?;
    s.set_read_timeout(Some(LIMIT)).ok()?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut head = [0u8; 12];
    s.read_exact(&mut head).ok()?;
    Some(matches!(head.get(9), Some(b'2' | b'3')))
}

fn shell(script: &str, cwd: &Path, env: &Vars, limit: Duration) -> Outcome {
    let (program, flag) = if cfg!(windows) {
        ("cmd", "/c")
    } else {
        ("/bin/sh", "-c")
    };
    let child = Command::new(program)
        .args([flag, script])
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            return Outcome {
                ok: false,
                tail: tail_of(&e.to_string()),
            };
        }
    };
    let printed = [
        child.stdout.take().map(drain),
        child.stderr.take().map(drain),
    ];
    let end = Instant::now() + limit;
    let (ok, timed_out) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (status.success(), false),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break (false, true);
            }
        }
    };
    // The pipes close when the check exits; a grandchild holding one
    // open must not hold the verdict up with it.
    let mut text = String::new();
    for rx in printed.into_iter().flatten() {
        if let Ok(part) = rx.recv_timeout(Duration::from_millis(200)) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&part);
        }
    }
    if timed_out {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("timed out after {}s", limit.as_secs()));
    }
    Outcome {
        ok,
        tail: tail_of(&text),
    }
}

/// Run a check now.
pub fn run(check: &Check, cwd: &Path, env: &Vars, limit: Duration) -> Outcome {
    match check {
        Check::None => Outcome::quiet(true),
        Check::Tcp(_) => {
            let ok = listening(check);
            Outcome {
                ok,
                tail: if ok {
                    String::new()
                } else {
                    format!(
                        "nothing listening at {}",
                        address(check).unwrap_or_default()
                    )
                },
            }
        }
        Check::Http(url) => {
            let ok = address(check)
                .and_then(|h| http_ok(url, &h))
                .unwrap_or(false);
            Outcome {
                ok,
                tail: if ok {
                    String::new()
                } else {
                    format!("no successful response from {url}")
                },
            }
        }
        Check::Cmd(script) => shell(script, cwd, env, limit),
        // Read off the screen by the service supervisor.
        Check::Log(_) => Outcome::quiet(false),
        Check::File(path) => {
            let full = cwd.join(path);
            let ok = full.exists();
            Outcome {
                ok,
                tail: if ok {
                    String::new()
                } else {
                    format!("{} does not exist", full.display())
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_command_check_returns_its_last_lines() {
        let out = shell(
            "i=1; while [ $i -le 30 ]; do echo line$i; i=$((i + 1)); done; echo oops >&2; exit 3",
            Path::new("."),
            &Vars::default(),
            LIMIT,
        );
        assert!(!out.ok);
        assert_eq!(out.tail.lines().count(), 20);
        assert!(out.tail.starts_with("line12\n"), "{}", out.tail);
        assert!(out.tail.ends_with("oops"), "{}", out.tail);
        assert!(!out.tail.lines().any(|l| l == "line11"));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_check_tail_is_capped_in_characters() {
        let out = shell(
            "printf '%3000s\\n' x; echo end; exit 1",
            Path::new("."),
            &Vars::default(),
            LIMIT,
        );
        assert!(!out.ok);
        assert!(
            out.tail.chars().count() <= 2000,
            "{}",
            out.tail.chars().count()
        );
        assert!(out.tail.ends_with("end"), "{}", out.tail);
    }

    #[test]
    fn a_missing_file_says_so() {
        let out = run(
            &Check::File("no-such-file-h1-check-said".into()),
            Path::new("."),
            &Vars::default(),
            LIMIT,
        );
        assert!(!out.ok);
        assert!(out.tail.ends_with("does not exist"), "{}", out.tail);
    }
}
