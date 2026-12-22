//! Health and done checks. The slow ones run on their own thread.

use crate::env::Vars;
use crate::plan::Check;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(10);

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

fn shell(script: &str, cwd: &Path, env: &Vars) -> bool {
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
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    let end = Instant::now() + LIMIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Run a check now. `screen` is what the process shows, for `log:` checks.
pub fn run(check: &Check, cwd: &Path, env: &Vars, screen: &str) -> bool {
    match check {
        Check::None => true,
        Check::Tcp(_) => listening(check),
        Check::Http(url) => address(check)
            .and_then(|h| http_ok(url, &h))
            .unwrap_or(false),
        Check::Cmd(script) => shell(script, cwd, env),
        Check::Log(text) => screen.contains(text.as_str()),
        Check::File(path) => cwd.join(path).exists(),
    }
}
