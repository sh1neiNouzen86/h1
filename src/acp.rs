//! ACP client: one agent process holds many sessions, one per owner.
//! Nothing public blocks: writes go through a writer thread fed by a
//! channel, a reader thread routes replies and updates, and a waiter
//! thread reaps the child. Opens made before `initialize` is answered
//! wait in the session list and are dispatched by the reader.
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// OpenCode reaches MCP tools through `execute`, which runs any script, the
/// network included. The one script a unit needs, reporting done, passes
/// without a rule, and only when it is exactly that.
fn only_done(call: &Value) -> bool {
    let Some(code) = call.pointer("/rawInput/code").and_then(Value::as_str) else {
        return false;
    };
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let code = code.trim_end_matches(';');
    let code = code.strip_prefix("return").unwrap_or(code);
    let code = code.strip_prefix("await").unwrap_or(code);
    matches!(code, "tools.h1.done({})" | "tools.h1.done()")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// The session id, sent before the first prompt.
    Session(String),
    Text(String),
    Tool {
        id: String,
        title: String,
        kind: String,
        status: String,
    },
    Tokens(u64),
    Ended(Result<String, String>),
    Closed,
    Gone,
}

#[derive(Default)]
struct ToolState {
    title: String,
    kind: String,
    status: String,
}
struct Session {
    seq: u64,
    owner: String,
    cwd: String,
    mcp: Vec<Value>,
    brief: String,
    allow: Vec<String>,
    id: Option<String>,
    new_sent: bool,
    closing: bool,
    close_since: Option<Instant>,
    tools: HashMap<String, ToolState>,
    mcp_calls: HashMap<String /*toolCallId*/, (String /*server*/, String /*tool*/)>,
    servers: Vec<String>,
}
#[derive(Clone, Copy)]
enum Req {
    Init,
    New,
    Prompt,
    Close,
}
struct Pending {
    req: Req,
    seq: u64,
    owner: String,
}
#[derive(Default)]
struct State {
    sessions: Vec<Session>,
    pending: HashMap<u64, Pending>,
    ready: bool,
    failed: bool,
    gone: bool,
    exited: bool,
    killed: bool,
    next_seq: u64,
}
struct Inner {
    out: Sender<(String, Out)>,
    writer: Mutex<Option<Sender<String>>>,
    state: Mutex<State>,
    next_id: AtomicU64,
    pid: u32,
}
pub struct Agent(Arc<Inner>);
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn kill_group(pid: u32) {
    #[cfg(unix)]
    let _ = unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
    #[cfg(not(unix))]
    let _ = pid;
}
fn error_text(err: &Value) -> String {
    err.get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| err.to_string())
}
impl Inner {
    // Callers hold the state lock while sending, so wire order matches
    // the order requests were registered. Both channels are unbounded,
    // so these sends never block.
    fn send(&self, msg: Value) {
        if let Some(tx) = lock(&self.writer).as_ref() {
            let _ = tx.send(msg.to_string());
        }
    }
    fn request(
        &self,
        st: &mut State,
        req: Req,
        seq: u64,
        owner: &str,
        method: &str,
        params: Value,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        st.pending.insert(
            id,
            Pending {
                req,
                seq,
                owner: owner.to_owned(),
            },
        );
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }
    fn emit(&self, owner: &str, out: Out) {
        let _ = self.out.send((owner.to_owned(), out));
    }
    fn dispatch_new(&self, st: &mut State) {
        if !st.ready || st.gone || st.failed {
            return;
        }
        for i in 0..st.sessions.len() {
            if st.sessions[i].new_sent {
                continue;
            }
            st.sessions[i].new_sent = true;
            let seq = st.sessions[i].seq;
            let owner = st.sessions[i].owner.clone();
            let cwd = std::mem::take(&mut st.sessions[i].cwd);
            let mcp = std::mem::take(&mut st.sessions[i].mcp);
            self.request(
                st,
                Req::New,
                seq,
                &owner,
                "session/new",
                json!({"cwd": cwd, "mcpServers": mcp}),
            );
        }
    }
    fn send_close(&self, st: &mut State, idx: usize) {
        let Some(sid) = st.sessions[idx].id.clone() else {
            return;
        };
        st.sessions[idx].close_since = Some(Instant::now());
        let seq = st.sessions[idx].seq;
        let owner = st.sessions[idx].owner.clone();
        self.send(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}),
        );
        self.request(
            st,
            Req::Close,
            seq,
            &owner,
            "session/close",
            json!({"sessionId": sid}),
        );
    }
    fn finish_locked(&self, st: &mut State) {
        if st.gone {
            return;
        }
        st.gone = true;
        let sessions = std::mem::take(&mut st.sessions);
        st.pending.clear();
        *lock(&self.writer) = None;
        for s in &sessions {
            self.emit(&s.owner, Out::Gone);
        }
    }
    fn finish(&self, exited: bool) {
        let mut st = lock(&self.state);
        if exited {
            st.exited = true;
        }
        self.finish_locked(&mut st);
    }
}
fn writer(inner: Arc<Inner>, mut stdin: ChildStdin, rx: Receiver<String>) {
    for line in rx {
        if writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .is_err()
        {
            inner.finish(false);
            return;
        }
    }
}
fn reader(inner: Arc<Inner>, stdout: ChildStdout) {
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        inner.handle(v);
    }
    inner.finish(false);
}
fn waiter(inner: Arc<Inner>, mut child: Child) {
    let _ = child.wait();
    inner.finish(true);
}
impl Inner {
    fn handle(&self, v: Value) {
        let is_request = v.get("id").is_some_and(|id| !id.is_null());
        match v.get("method").and_then(Value::as_str) {
            Some("session/update") if !is_request => self.update(&v),
            Some("session/request_permission") if is_request => self.permission(&v),
            Some(_) if is_request => {
                let st = lock(&self.state);
                if !st.gone {
                    self.send(json!({"jsonrpc": "2.0", "id": v["id"], "error": {"code": -32601, "message": "method not found"}}));
                }
            }
            Some(_) => {}
            None => self.response(&v),
        }
    }
    fn update(&self, v: &Value) {
        let Some(params) = v.get("params") else {
            return;
        };
        let Some(sid) = params.get("sessionId").and_then(Value::as_str) else {
            return;
        };
        let Some(u) = params.get("update") else {
            return;
        };
        let mut st = lock(&self.state);
        let Some(s) = st
            .sessions
            .iter_mut()
            .find(|s| s.id.as_deref() == Some(sid))
        else {
            return;
        };
        match u.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                if let Some(text) = u.pointer("/content/text").and_then(Value::as_str) {
                    let out = Out::Text(text.to_owned());
                    let owner = s.owner.clone();
                    self.emit(&owner, out);
                }
            }
            Some("tool_call" | "tool_call_update") => {
                let id = u
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if u.pointer("/_meta/is_mcp_tool_call")
                    .and_then(Value::as_bool)
                    == Some(true)
                    && let (Some(server), Some(tool_name)) = (
                        u.pointer("/rawInput/server").and_then(Value::as_str),
                        u.pointer("/rawInput/tool").and_then(Value::as_str),
                    )
                {
                    s.mcp_calls
                        .insert(id.clone(), (server.to_owned(), tool_name.to_owned()));
                }
                let tool = s.tools.entry(id.clone()).or_default();
                if let Some(x) = u.get("title").and_then(Value::as_str) {
                    tool.title = x.to_owned();
                }
                if let Some(x) = u.get("kind").and_then(Value::as_str) {
                    tool.kind = x.to_owned();
                }
                if let Some(x) = u.get("status").and_then(Value::as_str) {
                    tool.status = x.to_owned();
                }
                let out = Out::Tool {
                    id,
                    title: tool.title.clone(),
                    kind: tool.kind.clone(),
                    status: tool.status.clone(),
                };
                let owner = s.owner.clone();
                self.emit(&owner, out);
            }
            Some("usage_update") => {
                if let Some(used) = u.get("used").and_then(Value::as_u64) {
                    let owner = s.owner.clone();
                    self.emit(&owner, Out::Tokens(used));
                }
            }
            _ => {}
        }
    }
    fn permission(&self, v: &Value) {
        let params = v.get("params");
        let sid = params
            .and_then(|p| p.get("sessionId"))
            .and_then(Value::as_str);
        let call = params.and_then(|p| p.get("toolCall"));
        let name = call.and_then(|c| c.get("name")).and_then(Value::as_str);
        let kind = call.and_then(|c| c.get("kind")).and_then(Value::as_str);
        let options = params
            .and_then(|p| p.get("options"))
            .and_then(Value::as_array);
        let st = lock(&self.state);
        let mcp_approval = v
            .pointer("/params/_meta/is_mcp_tool_approval")
            .and_then(Value::as_bool)
            == Some(true);
        let mcp_id = v
            .pointer("/params/toolCall/toolCallId")
            .and_then(Value::as_str);
        let allowed = sid
            .and_then(|sid| st.sessions.iter().find(|s| s.id.as_deref() == Some(sid)))
            .is_some_and(|s| {
                if mcp_approval {
                    return mcp_id.and_then(|id| s.mcp_calls.get(id)).is_some_and(
                        |(server, tool)| {
                            s.servers.iter().any(|x| x == server)
                                || s.allow.iter().any(|a| a == &format!("{server}_{tool}"))
                        },
                    );
                }
                s.allow
                    .iter()
                    .any(|a| Some(a.as_str()) == name || Some(a.as_str()) == kind)
                    || name == Some("execute") && call.is_some_and(only_done)
            });
        let want = if allowed { "allow_once" } else { "reject_once" };
        let option = options
            .and_then(|options| {
                options
                    .iter()
                    .find(|o| o.get("kind").and_then(Value::as_str) == Some(want))
            })
            .and_then(|o| o.get("optionId"))
            .and_then(Value::as_str);
        let outcome = match option {
            Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
            None => json!({"outcome": "cancelled"}),
        };
        if !st.gone {
            self.send(json!({"jsonrpc": "2.0", "id": v["id"], "result": {"outcome": outcome}}));
        }
    }
    fn response(&self, v: &Value) {
        let Some(id) = v.get("id").and_then(Value::as_u64) else {
            return;
        };
        let mut st = lock(&self.state);
        let Some(p) = st.pending.remove(&id) else {
            return;
        };
        match p.req {
            Req::Init => {
                if v.get("error").is_some() {
                    st.failed = true;
                    self.finish_locked(&mut st);
                } else {
                    st.ready = true;
                    self.dispatch_new(&mut st);
                }
            }
            Req::New => {
                let Some(idx) = st.sessions.iter().position(|s| s.seq == p.seq) else {
                    return;
                };
                if let Some(err) = v.get("error") {
                    let s = st.sessions.remove(idx);
                    self.emit(&s.owner, Out::Ended(Err(error_text(err))));
                    return;
                }
                let Some(sid) = v
                    .pointer("/result/sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    let s = st.sessions.remove(idx);
                    self.emit(
                        &s.owner,
                        Out::Ended(Err("session/new: no sessionId".into())),
                    );
                    return;
                };
                st.sessions[idx].id = Some(sid.clone());
                if st.sessions[idx].closing {
                    self.send_close(&mut st, idx);
                } else {
                    self.emit(&p.owner, Out::Session(sid.clone()));
                    let brief = std::mem::take(&mut st.sessions[idx].brief);
                    let params =
                        json!({"sessionId": sid, "prompt": [{"type": "text", "text": brief}]});
                    self.request(
                        &mut st,
                        Req::Prompt,
                        p.seq,
                        &p.owner,
                        "session/prompt",
                        params,
                    );
                }
            }
            Req::Prompt => {
                if st.sessions.iter().any(|s| s.seq == p.seq) {
                    let out = match v.get("error") {
                        Some(err) => Out::Ended(Err(error_text(err))),
                        None => Out::Ended(Ok(v
                            .pointer("/result/stopReason")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned())),
                    };
                    self.emit(&p.owner, out);
                }
            }
            Req::Close => {
                if let Some(idx) = st.sessions.iter().position(|s| s.seq == p.seq) {
                    let s = st.sessions.remove(idx);
                    self.emit(&s.owner, Out::Closed);
                }
            }
        }
    }
}
impl Agent {
    /// Spawn `argv` in its own process group with exactly `env`, then send
    /// `initialize`. Returns at once; opens queue until it is answered.
    pub fn start(
        argv: &[String],
        env: &crate::env::Vars,
        cwd: &Path,
        out: Sender<(String, Out)>,
    ) -> Result<Agent, String> {
        let Some((prog, args)) = argv.split_first() else {
            return Err("empty command".into());
        };
        let mut cmd = Command::new(prog);
        cmd.args(args).env_clear().envs(env).current_dir(cwd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let pid = child.id();
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            kill_group(pid);
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Err("no stdio pipes".into());
        };
        let (wtx, wrx) = mpsc::channel::<String>();
        let inner = Arc::new(Inner {
            out,
            writer: Mutex::new(Some(wtx)),
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            pid,
        });
        {
            let mut st = lock(&inner.state);
            let params = json!({"protocolVersion": 1, "clientCapabilities": {}});
            inner.request(&mut st, Req::Init, 0, "", "initialize", params);
        }
        let clone = inner.clone();
        std::thread::spawn(move || writer(clone, stdin, wrx));
        let clone = inner.clone();
        std::thread::spawn(move || reader(clone, stdout));
        let clone = inner.clone();
        std::thread::spawn(move || waiter(clone, child));
        Ok(Agent(inner))
    }
    /// Open a session for `owner`: `session/new`, then `session/prompt`
    /// with `brief`. `allow` names tool kinds or names that may take the
    /// `allow_once` permission option; everything else is rejected.
    pub fn open(
        &self,
        owner: String,
        cwd: &Path,
        mcp: Vec<Value>,
        brief: String,
        allow: Vec<String>,
    ) {
        let mut st = lock(&self.0.state);
        if st.gone || st.failed {
            self.0.emit(&owner, Out::Gone);
            return;
        }
        st.next_seq += 1;
        let seq = st.next_seq;
        let servers = mcp
            .iter()
            .filter_map(|e| e.get("name").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
        st.sessions.push(Session {
            seq,
            owner,
            cwd: cwd.display().to_string(),
            mcp,
            brief,
            allow,
            id: None,
            new_sent: false,
            closing: false,
            close_since: None,
            tools: HashMap::new(),
            mcp_calls: HashMap::new(),
            servers,
        });
        self.0.dispatch_new(&mut st);
    }
    /// `session/cancel`, then `session/close`. Before the session id is
    /// known the close is deferred until `session/new` answers, and the
    /// prompt is never sent.
    pub fn cancel(&self, owner: &str) {
        let mut st = lock(&self.0.state);
        let Some(idx) = st.sessions.iter().position(|s| s.owner == owner) else {
            return;
        };
        if st.sessions[idx].closing {
            return;
        }
        st.sessions[idx].closing = true;
        if st.sessions[idx].id.is_some() {
            self.0.send_close(&mut st, idx);
        }
    }
    /// Kill the process if a `session/close` has been unanswered for 10 s.
    pub fn tick(&self) {
        let overdue = {
            let st = lock(&self.0.state);
            st.sessions.iter().any(|s| {
                s.close_since
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(10))
            })
        };
        if overdue {
            self.kill();
        }
    }
    /// Sessions opened and not yet closed or gone.
    pub fn sessions(&self) -> usize {
        lock(&self.0.state).sessions.len()
    }
    /// False once the process or its pipes are gone; Gone has then been sent.
    pub fn alive(&self) -> bool {
        !lock(&self.0.state).gone
    }
    pub fn pid(&self) -> u32 {
        self.0.pid
    }
    /// SIGKILL the whole process group. Open sessions get `Gone` when
    /// the process ends; reaping happens on the waiter thread.
    pub fn kill(&self) {
        {
            let mut st = lock(&self.0.state);
            if st.exited || st.killed {
                return;
            }
            st.killed = true;
        }
        kill_group(self.0.pid);
    }
}
impl Drop for Agent {
    fn drop(&mut self) {
        self.kill();
    }
}
