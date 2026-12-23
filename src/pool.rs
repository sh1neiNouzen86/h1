//! One stdio tool server shared by many callers: the pool is its only client, renumbers request ids and sends each answer back to its caller.
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
pub struct Spec {
    pub run: Vec<String>,
    pub env: Vec<(String, String)>,
    pub calls: usize,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    Start(String),
    Busy,
    Unknown,
    Timeout,
    Cancelled,
}
enum Incoming {
    Response(Value),
    Progress(Value),
    Cancelled,
}
type Tx = Sender<Incoming>;
struct Inner {
    writer: Mutex<ChildStdin>,
    pending: Mutex<HashMap<u64, (String, Value, Tx)>>, // pool id -> owner, caller id, waiter
    gate: Mutex<(usize, usize, Instant)>,              // in flight, waiting, last call ended
    gate_cv: Condvar,
    alive: AtomicBool,
    cancel: AtomicBool, // send notifications/cancelled on timeout; off while handshaking
    next_id: AtomicU64,
    calls: AtomicUsize, // at least 1 while handshaking, then spec.calls
}
pub struct Server(Arc<Inner>, Mutex<Child>, Value, Instant); // inner, child, hello, started
struct Guard<'a>(&'a Inner);
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn kill(child: &mut Child) {
    #[cfg(unix)]
    let _ = unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
    #[cfg(not(unix))]
    let _ = child.kill();
    let _ = child.wait();
}
fn reader(inner: Arc<Inner>, stdout: ChildStdout) {
    let num = |v: Option<&Value>| v.and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v.get("method").and_then(Value::as_str) {
            Some(_) if v.get("id").is_some_and(|id| !id.is_null()) => {
                inner.send(&json!({"jsonrpc": "2.0", "id": v["id"], "error": {"code": -32601, "message": "not supported by the pool"}}));
            }
            Some("notifications/progress") => {
                let token = num(v
                    .pointer("/params/progressToken")
                    .or_else(|| v.pointer("/params/_meta/progressToken")));
                if let Some(tx) =
                    token.and_then(|t| lock(&inner.pending).get(&t).map(|e| e.2.clone()))
                {
                    let _ = tx.send(Incoming::Progress(v));
                }
            }
            Some(_) => {}
            None => {
                if let Some(tx) = num(v.get("id")).and_then(|id| lock(&inner.pending).remove(&id)) {
                    let _ = tx.2.send(Incoming::Response(v));
                }
            }
        }
    }
    inner.shutdown();
}
impl Inner {
    fn send(&self, msg: &Value) -> bool {
        let ok = writeln!(lock(&self.writer), "{msg}").is_ok();
        if !ok {
            self.shutdown();
        }
        ok
    }
    fn shutdown(&self) {
        if self.alive.swap(false, Ordering::SeqCst) {
            lock(&self.pending).clear();
            self.gate_cv.notify_all();
        }
    }
    fn register(&self, id: u64, owner: &str, caller_id: Value, tx: Tx) -> bool {
        let mut pending = lock(&self.pending);
        self.alive
            .load(Ordering::SeqCst)
            .then(|| pending.insert(id, (owner.to_owned(), caller_id, tx)))
            .is_some()
    }
    fn admit(&self, end: Instant) -> Result<Guard<'_>, Fail> {
        let limit = self.calls.load(Ordering::SeqCst);
        let mut gate = lock(&self.gate);
        if gate.0 >= limit && gate.1 >= 64 && self.alive.load(Ordering::SeqCst) {
            return Err(Fail::Busy);
        }
        gate.1 += 1;
        loop {
            if !self.alive.load(Ordering::SeqCst) {
                gate.1 -= 1;
                return Err(Fail::Unknown);
            }
            if gate.0 < limit {
                gate.1 -= 1;
                gate.0 += 1;
                return Ok(Guard(self));
            }
            let now = Instant::now();
            if now >= end {
                gate.1 -= 1;
                return Err(Fail::Timeout);
            }
            gate = self
                .gate_cv
                .wait_timeout(gate, end - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let mut gate = lock(&self.0.gate);
        gate.0 = gate.0.saturating_sub(1);
        gate.2 = Instant::now();
        self.0.gate_cv.notify_all();
    }
}
impl Server {
    pub fn start(spec: &Spec, cwd: &std::path::Path) -> Result<Server, Fail> {
        if spec.run.is_empty() {
            return Err(Fail::Start("empty command".into()));
        }
        let mut cmd = Command::new(&spec.run[0]);
        cmd.args(&spec.run[1..])
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|e| Fail::Start(e.to_string()))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            kill(&mut child);
            return Err(Fail::Start("no stdio pipes".into()));
        };
        let inner = Arc::new(Inner {
            writer: Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            gate: Mutex::new((0, 0, Instant::now())),
            gate_cv: Condvar::new(),
            alive: AtomicBool::new(true),
            cancel: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            calls: AtomicUsize::new(spec.calls.max(1)),
        });
        let clone = inner.clone();
        std::thread::spawn(move || reader(clone, stdout));
        let mut server = Server(inner, Mutex::new(child), Value::Null, Instant::now());
        let msg = json!({"jsonrpc": "2.0", "id": 0, "method": "server/discover"});
        if let Ok(resp) = server.call("", msg, Duration::from_secs(3), &mut |_| {})
            && let Some(result) = resp.get("result")
        {
            server.2 = result.clone();
        } else {
            let params = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "h1", "version": env!("CARGO_PKG_VERSION")}});
            let msg = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": params});
            match server.call("", msg, Duration::from_secs(30), &mut |_| {}) {
                Ok(resp)
                    if resp.get("result").is_some()
                        && server.0.send(
                            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                        ) =>
                {
                    server.2 = resp["result"].clone();
                }
                _ => return Err(Fail::Start("initialize failed".into())),
            }
        }
        server.0.calls.store(spec.calls, Ordering::SeqCst);
        server.0.cancel.store(true, Ordering::SeqCst);
        Ok(server)
    }
    pub fn pid(&self) -> u32 {
        lock(&self.1).id()
    }
    pub fn hello(&self) -> &Value {
        &self.2
    }
    pub fn lived(&self) -> Duration {
        self.3.elapsed()
    }
    /// Cancel owner's in-flight call with that caller id; a late reply is ignored
    /// because its pending entry is gone. False when no such call is in flight.
    pub fn cancel(&self, owner: &str, caller_id: &Value) -> bool {
        let found = {
            let mut pending = lock(&self.0.pending);
            let id = pending
                .iter()
                .find(|(_, entry)| entry.0 == owner && &entry.1 == caller_id)
                .map(|(id, _)| *id);
            id.and_then(|id| pending.remove(&id).map(|entry| (id, entry.2)))
        };
        let Some((id, tx)) = found else {
            return false;
        };
        self.0.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}));
        let _ = tx.send(Incoming::Cancelled);
        true
    }
    pub fn alive(&self) -> bool {
        self.0.alive.load(Ordering::SeqCst)
    }
    pub fn idle(&self) -> Duration {
        let gate = lock(&self.0.gate);
        if gate.0 == 0 {
            gate.2.elapsed()
        } else {
            Duration::ZERO
        }
    }
    /// Blocks the caller's thread; never call it on the daemon's core thread.
    pub fn call(
        &self,
        owner: &str,
        mut request: Value,
        limit: Duration,
        progress: &mut dyn FnMut(Value),
    ) -> Result<Value, Fail> {
        let cap = Instant::now() + Duration::from_secs(30 * 60);
        let until = |from: Instant| from.checked_add(limit).map_or(cap, |d| d.min(cap));
        let mut deadline = until(Instant::now());
        let _guard = self.0.admit(deadline)?;
        let caller_id = request.get("id").cloned();
        let token = request.pointer("/params/_meta/progressToken").cloned();
        let id = self.0.next_id.fetch_add(1, Ordering::SeqCst);
        request["id"] = json!(id);
        if token.is_some() {
            request["params"]["_meta"]["progressToken"] = json!(id);
        }
        let (tx, rx) = mpsc::channel();
        let registered = self
            .0
            .register(id, owner, caller_id.clone().unwrap_or(Value::Null), tx);
        if !registered || !self.0.send(&request) {
            lock(&self.0.pending).remove(&id);
            return Err(Fail::Unknown);
        }
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Incoming::Response(mut v)) => {
                    v["id"] = caller_id.unwrap_or(Value::Null);
                    return Ok(v);
                }
                Ok(Incoming::Progress(mut v)) if token.is_some() => {
                    let tok = token.as_ref().unwrap();
                    for ptr in ["/params/progressToken", "/params/_meta/progressToken"] {
                        let _ = v.pointer_mut(ptr).map(|s| *s = tok.clone());
                    }
                    progress(v);
                    deadline = until(Instant::now());
                }
                Ok(Incoming::Progress(_)) => {}
                Ok(Incoming::Cancelled) => return Err(Fail::Cancelled),
                Err(RecvTimeoutError::Disconnected) => return Err(Fail::Unknown),
                Err(RecvTimeoutError::Timeout) => {
                    lock(&self.0.pending).remove(&id);
                    if self.0.cancel.load(Ordering::SeqCst) {
                        self.0.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}));
                    }
                    return Err(Fail::Timeout);
                }
            }
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.0.shutdown();
        kill(&mut lock(&self.1));
    }
}
