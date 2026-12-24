//! Talking to the scope's daemon, and starting it when it is not there.

use crate::scope;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a running daemon leaves in its scope folder, readable by its owner only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Info {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub scope: PathBuf,
}

pub fn info_file(state: &Path) -> PathBuf {
    state.join("daemon.json")
}

// A read timeout means Linux does not restart the read after SIGSTOP/SIGCONT, so retry EINTR.
fn read_some(s: &mut TcpStream, buf: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match s.read(buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}

pub struct Client {
    pub info: Info,
    unit_token: Option<String>,
}

impl Client {
    fn unit(scope: &Path) -> Option<Client> {
        let token = std::env::var("H1_UNIT_TOKEN").ok()?;
        let url = std::env::var("H1_UNIT_URL").ok()?;
        let unit_scope = std::env::var("H1_SCOPE").ok()?;
        if Path::new(&unit_scope) != scope {
            return None;
        }
        let port = url
            .strip_prefix("http://")
            .and_then(|rest| rest.split('/').next())
            .and_then(|host| host.rsplit(':').next())
            .and_then(|port| port.parse().ok())
            .unwrap_or(0);
        Some(Client {
            info: Info {
                port,
                token: String::new(),
                pid: 0,
                scope: scope.to_path_buf(),
            },
            unit_token: Some(token),
        })
    }

    /// A client for a daemon record already read from disk. Looking only:
    /// this never starts a daemon.
    pub fn from_info(info: Info) -> Client {
        Client {
            info,
            unit_token: None,
        }
    }

    /// The running daemon of this scope, if there is one.
    pub fn find(scope: &Path) -> Option<Client> {
        if let Some(client) = Client::unit(scope) {
            client.call("ping", json!({})).ok()?;
            return Some(client);
        }
        let text = std::fs::read_to_string(info_file(&scope::state_dir(scope))).ok()?;
        let client = Client {
            info: serde_json::from_str(&text).ok()?,
            unit_token: None,
        };
        client.call("ping", json!({})).ok()?;
        Some(client)
    }

    /// Stop the daemon and wait until it is gone.
    pub fn down(&self) -> Result<(), String> {
        self.call("down", json!({}))?;
        let end = Instant::now() + Duration::from_secs(15);
        while self.call("ping", json!({})).is_ok() {
            if Instant::now() > end {
                return Err("the daemon did not stop".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    /// The running daemon, started first if needed.
    pub fn start(scope: &Path) -> Result<Client, String> {
        if let Some(c) = Client::unit(scope) {
            c.call("ping", json!({}))?;
            return Ok(c);
        }
        if let Some(c) = Client::find(scope) {
            if c.call("ping", json!({}))?["stopping"] != true {
                return Ok(c);
            }
            c.down()?;
        }
        let state = scope::state_dir(scope);
        std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
        let log = std::fs::File::create(state.join("daemon.log")).map_err(|e| e.to_string())?;
        let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
        cmd.arg("daemon")
            .env("H1_SCOPE", scope)
            .current_dir(scope)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log);
        // The daemon outlives whatever agent or shell first asked for it.
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(crate::env::is_leak) {
                cmd.env_remove(name);
            }
        }
        #[cfg(unix)]
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        cmd.spawn()
            .map_err(|e| format!("cannot start the daemon: {e}"))?;
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
            if let Some(c) = Client::find(scope) {
                return Ok(c);
            }
        }
        Err(format!(
            "the daemon did not come up; see {}",
            state.join("daemon.log").display()
        ))
    }

    pub fn call(&self, path: &str, body: Value) -> Result<Value, String> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.info.port));
        let io = |e: std::io::Error| format!("daemon: {e}");
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(io)?;
        s.set_read_timeout(Some(Duration::from_secs(30)))
            .map_err(io)?;
        let body = body.to_string();
        let auth = match &self.unit_token {
            Some(token) => format!("Authorization: Bearer {token}"),
            None => format!("x-h1-token: {}", self.info.token),
        };
        write!(
            s,
            "POST /v1/{path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .map_err(io)?;
        // Read the headers, then exactly the length they announce.
        let mut data = Vec::new();
        let mut buf = [0u8; 16384];
        let (status, start, length) = loop {
            let n = read_some(&mut s, &mut buf).map_err(io)?;
            if n == 0 {
                return Err("daemon closed the connection".into());
            }
            data.extend_from_slice(&buf[..n]);
            let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let status: u16 = head
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .ok_or("daemon sent no status")?;
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse().ok())
                .ok_or("daemon sent no length")?;
            break (status, end + 4, length);
        };
        while data.len() < start + length {
            let n = read_some(&mut s, &mut buf).map_err(io)?;
            if n == 0 {
                return Err("daemon closed the connection".into());
            }
            data.extend_from_slice(&buf[..n]);
        }
        let value: Value = serde_json::from_slice(&data[start..start + length])
            .map_err(|e| format!("daemon sent bad JSON: {e}"))?;
        if status == 200 {
            Ok(value)
        } else {
            Err(value["error"]
                .as_str()
                .unwrap_or("request failed")
                .to_owned())
        }
    }
}
