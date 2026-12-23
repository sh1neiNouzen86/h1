//! Which pool copy answers a unit's request, and what the pool answers itself.

use crate::bus::Bus;
use crate::env::Vars;
use crate::plan::{Mcp, Share};
use crate::pool::{Fail, Server, Spec};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
type Slot = Arc<Mutex<Option<Arc<Server>>>>;
#[derive(Debug)]
pub enum Reply {
    Json(Value),
    Accepted,
    NotFound,
}
pub struct Pool {
    mcps: Vec<Mcp>,
    cwd: PathBuf,
    env: Vars,
    bus: Arc<Bus>,
    slots: Mutex<HashMap<(String, Option<String>), Slot>>,
    hellos: Mutex<HashMap<String, Value>>,
    lists: Mutex<HashMap<String, Value>>,
    dropped: Mutex<Vec<Weak<Server>>>,
    restarts: Mutex<HashMap<(String, Option<String>), u32>>, // slot key -> restarts in a row
}
impl Pool {
    pub fn new(mcps: Vec<Mcp>, cwd: PathBuf, env: Vars, bus: Arc<Bus>) -> Self {
        Self {
            mcps,
            cwd,
            env,
            bus,
            slots: Mutex::new(HashMap::new()),
            hellos: Mutex::new(HashMap::new()),
            lists: Mutex::new(HashMap::new()),
            dropped: Mutex::new(Vec::new()),
            restarts: Mutex::new(HashMap::new()),
        }
    }
    /// Answer one message; blocks, so never call on the daemon's core thread.
    pub fn handle(
        &self,
        name: &str,
        unit: &str,
        message: Value,
        progress: &mut dyn FnMut(Value),
    ) -> Reply {
        let Some(mcp) = self.mcps.iter().find(|m| m.name == name) else {
            return Reply::NotFound;
        };
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return Reply::Accepted;
        };
        if method == "notifications/cancelled" {
            if let Some(request_id) = message.pointer("/params/requestId") {
                self.cancel(name, unit, request_id);
            }
            return Reply::Accepted;
        }
        if method.starts_with("notifications/") {
            return Reply::Accepted;
        }
        let method = method.to_owned();
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        if method == "ping" {
            return result(id, json!({}));
        }
        let tool = if method == "tools/call" {
            message
                .pointer("/params/name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            None
        };
        if let Some(tool) = &tool
            && denied(&mcp.deny, tool)
        {
            return error(id, -32602, "denied by the plan");
        }
        let no_cursor = message.pointer("/params/cursor").is_none();
        if method == "initialize" || method == "server/discover" {
            if let Some(hello) = lock(&self.hellos).get(&mcp.name).cloned() {
                return hello_reply(mcp, &hello, &message, id, &method);
            }
        } else if method == "tools/list"
            && no_cursor
            && let Some(mut cached) = lock(&self.lists).get(&mcp.name).cloned()
        {
            strip_denied(mcp, &mut cached);
            return result(id, cached);
        }
        let mut server = match self.server(mcp, unit) {
            Ok(server) => server,
            Err(fail) => return fail_reply(id, fail),
        };
        match method.as_str() {
            "initialize" | "server/discover" => {
                let hello = server.hello().clone();
                lock(&self.hellos).insert(mcp.name.clone(), hello.clone());
                hello_reply(mcp, &hello, &message, id, &method)
            }
            _ => {
                let mut seq = None;
                if let Some(tool) = &tool {
                    let detail = format!("{}.{}", mcp.name, tool);
                    seq = if self.read_only(&mcp.name, tool) {
                        Some(self.bus.publish("reading", unit, detail))
                    } else {
                        self.bus.publish_synced("started", unit, detail)
                    };
                    // A call that may change something leaves only once it is on record.
                    if seq.is_none() {
                        return error(
                            id,
                            -32000,
                            "h1 could not record the call, so it was not sent",
                        );
                    }
                }
                let began = Instant::now();
                let mut outcome =
                    server.call(unit, message.clone(), Duration::from_secs(120), progress);
                if matches!(outcome, Err(Fail::Unknown)) && method != "tools/call" {
                    // A list or other read is safe to ask once more on a fresh
                    // copy; a tools/call is never repeated.
                    outcome = match self.server(mcp, unit) {
                        Ok(fresh) => {
                            server = fresh;
                            server.call(unit, message, Duration::from_secs(120), progress)
                        }
                        Err(fail) => Err(fail),
                    };
                }
                match outcome {
                    Ok(mut response) => {
                        if let (Some(tool), Some(seq)) = (&tool, seq) {
                            let error = response.get("error").is_some_and(|e| !e.is_null())
                                || response.pointer("/result/isError").and_then(Value::as_bool)
                                    == Some(true);
                            self.bus.publish(
                                "call_done",
                                unit,
                                format!(
                                    "{}.{} #{} {} {} ms {} B",
                                    mcp.name,
                                    tool,
                                    seq,
                                    if error { "error" } else { "ok" },
                                    began.elapsed().as_millis(),
                                    serde_json::to_vec(&response).map_or(0, |v| v.len()),
                                ),
                            );
                        }
                        if method == "tools/list" {
                            if no_cursor
                                && let Some(list) = response.get("result")
                                && list.get("nextCursor").is_none()
                            {
                                lock(&self.lists).insert(mcp.name.clone(), list.clone());
                            }
                            if let Some(list) = response.get_mut("result") {
                                strip_denied(mcp, list);
                            }
                        }
                        Reply::Json(response)
                    }
                    Err(fail) => {
                        if let (Some(tool), Some(seq)) = (&tool, seq) {
                            match &fail {
                                Fail::Unknown => {
                                    self.bus.publish(
                                        "unknown",
                                        unit,
                                        format!("{}.{} #{}", mcp.name, tool, seq),
                                    );
                                }
                                fail => {
                                    self.bus.publish(
                                        "failed",
                                        unit,
                                        format!(
                                            "{}.{} #{} {}",
                                            mcp.name,
                                            tool,
                                            seq,
                                            fail_reason(fail),
                                        ),
                                    );
                                }
                            }
                        }
                        if matches!(fail, Fail::Unknown) {
                            self.note_dropped(unit, &mcp.name, &server);
                        }
                        fail_reply(id, fail)
                    }
                }
            }
        }
    }
    pub fn drop_unit(&self, unit: &str) {
        lock(&self.slots).retain(|key, _| key.1.as_deref() != Some(unit));
        lock(&self.restarts).retain(|key, _| key.1.as_deref() != Some(unit));
    }
    pub fn close_idle(&self) {
        let shared: Vec<(String, Slot)> = lock(&self.slots)
            .iter()
            .filter(|(key, _)| key.1.is_none())
            .map(|(key, slot)| (key.0.clone(), Arc::clone(slot)))
            .collect();
        for (name, slot) in shared {
            let Some(mcp) = self.mcps.iter().find(|m| m.name == name) else {
                continue;
            };
            let idle = lock(&slot)
                .as_ref()
                .filter(|s| s.idle() > Duration::from_millis(mcp.idle_ms))
                .cloned();
            if let Some(server) = idle {
                let removed = {
                    let mut map = lock(&self.slots);
                    let key = (name.clone(), None);
                    if map.get(&key).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                        map.remove(&key);
                        true
                    } else {
                        false
                    }
                };
                if removed {
                    self.note_dropped("", &name, &server);
                }
            }
        }
    }
    pub fn pids(&self) -> Vec<u32> {
        let slots: Vec<Slot> = lock(&self.slots).values().cloned().collect();
        let mut seen = HashSet::new();
        let mut pids = Vec::new();
        for slot in slots {
            if let Ok(guard) = slot.try_lock()
                && let Some(server) = guard.as_ref().filter(|s| s.alive())
                && seen.insert(Arc::as_ptr(server))
            {
                pids.push(server.pid());
            }
        }
        pids
    }
    pub fn running(&self) -> usize {
        self.pids().len()
    }
    /// End this unit's call in flight on that server, if there is one.
    pub fn cancel(&self, name: &str, unit: &str, request_id: &Value) {
        let slots: Vec<Slot> = {
            let map = lock(&self.slots);
            [
                (name.to_owned(), None),
                (name.to_owned(), Some(unit.to_owned())),
            ]
            .iter()
            .filter_map(|key| map.get(key).cloned())
            .collect()
        };
        for slot in slots {
            // try_lock: a copy still starting holds its slot lock and has no
            // call in flight on it yet, so there is nothing to cancel there.
            if let Ok(guard) = slot.try_lock()
                && let Some(server) = guard.as_ref()
            {
                server.cancel(unit, request_id);
            }
        }
    }
    fn read_only(&self, server: &str, tool: &str) -> bool {
        lock(&self.lists).get(server).is_some_and(|list| {
            list.get("tools")
                .and_then(Value::as_array)
                .is_some_and(|tools| {
                    tools.iter().any(|t| {
                        t.get("name").and_then(Value::as_str) == Some(tool)
                            && t.pointer("/annotations/readOnlyHint")
                                .and_then(Value::as_bool)
                                == Some(true)
                    })
                })
        })
    }
    fn note_dropped(&self, pane: &str, name: &str, server: &Arc<Server>) {
        let mut dropped = lock(&self.dropped);
        dropped.retain(|weak| weak.upgrade().is_some());
        if dropped
            .iter()
            .any(|weak| weak.upgrade().is_some_and(|s| Arc::ptr_eq(&s, server)))
        {
            return;
        }
        dropped.push(Arc::downgrade(server));
        self.bus.publish("dropped", pane, name.to_owned());
    }
    fn slot(&self, key: (String, Option<String>)) -> Slot {
        Arc::clone(lock(&self.slots).entry(key).or_default())
    }
    fn server(&self, mcp: &Mcp, unit: &str) -> Result<Arc<Server>, Fail> {
        match &mcp.share {
            Share::Scope => {
                let key = (mcp.name.clone(), None);
                self.get_or_start(mcp, unit, &key, &self.slot(key.clone()))
            }
            Share::Unit => {
                let key = (mcp.name.clone(), Some(unit.to_owned()));
                self.get_or_start(mcp, unit, &key, &self.slot(key.clone()))
            }
            Share::Auto => self.auto(mcp, unit),
        }
    }
    fn auto(&self, mcp: &Mcp, unit: &str) -> Result<Arc<Server>, Fail> {
        let shared_key = (mcp.name.clone(), None);
        let shared = self.slot(shared_key.clone());
        if lock(&shared).as_ref().is_some_and(|s| july(s.hello())) {
            return self.get_or_start(mcp, unit, &shared_key, &shared);
        }
        let own_key = (mcp.name.clone(), Some(unit.to_owned()));
        let own = self.slot(own_key.clone());
        let server = self.get_or_start(mcp, unit, &own_key, &own)?;
        if !july(server.hello()) {
            return Ok(server);
        }
        let (chosen, filed) = {
            let mut guard = lock(&shared);
            match guard.as_ref() {
                Some(existing) if existing.alive() && july(existing.hello()) => {
                    (Arc::clone(existing), true)
                }
                Some(existing) if existing.alive() => (Arc::clone(&server), false),
                _ => {
                    *guard = Some(Arc::clone(&server));
                    (Arc::clone(&server), true)
                }
            }
        };
        if filed {
            let mut map = lock(&self.slots);
            let key = (mcp.name.clone(), Some(unit.to_owned()));
            if map.get(&key).is_some_and(|s| Arc::ptr_eq(s, &own)) {
                map.remove(&key);
            }
        }
        Ok(chosen)
    }
    fn get_or_start(
        &self,
        mcp: &Mcp,
        unit: &str,
        key: &(String, Option<String>),
        slot: &Slot,
    ) -> Result<Arc<Server>, Fail> {
        let mut guard = lock(slot);
        if let Some(server) = guard.as_ref().filter(|s| s.alive()) {
            return Ok(Arc::clone(server));
        }
        if let Some(dead) = guard.take() {
            lock(&self.hellos).remove(&mcp.name);
            lock(&self.lists).remove(&mcp.name);
            self.note_dropped(unit, &mcp.name, &dead);
            let mut restarts = lock(&self.restarts);
            let count = restarts.entry(key.clone()).or_insert(0);
            // Forgiven after the same healthy time as a service.
            if dead.lived() >= crate::services::CALM {
                *count = 0;
            }
            *count += 1;
            if *count > 3 {
                if *count == 4 {
                    let detail = format!("{} gave up after 3 restarts", mcp.name);
                    self.bus.publish("failed", unit, detail);
                }
                return Err(Fail::Start(
                    "the server keeps dying; h1 gave up restarting it".into(),
                ));
            }
        } else if lock(&self.restarts)
            .get(key)
            .is_some_and(|count| *count > 3)
        {
            // The slot is empty because the cap already refused a restart.
            return Err(Fail::Start(
                "the server keeps dying; h1 gave up restarting it".into(),
            ));
        }
        let mut env = self.env.clone();
        env.extend(mcp.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        let spec = Spec {
            run: mcp.run.clone(),
            env: env.into_iter().collect(),
            calls: usize::try_from(mcp.calls).unwrap_or(usize::MAX),
        };
        let server = Arc::new(Server::start(&spec, &self.cwd)?);
        *guard = Some(Arc::clone(&server));
        self.bus.publish("connected", unit, mcp.name.clone());
        Ok(server)
    }
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
fn july(hello: &Value) -> bool {
    hello.get("protocolVersion").is_none()
}
fn denied(patterns: &[String], tool: &str) -> bool {
    patterns
        .iter()
        .any(|pattern| match pattern.strip_suffix('*') {
            Some(prefix) => tool.starts_with(prefix),
            None => pattern == tool,
        })
}
fn hello_reply(mcp: &Mcp, hello: &Value, message: &Value, id: Value, method: &str) -> Reply {
    match method {
        "initialize" => result(id, initialize(mcp, hello, message)),
        _ if july(hello) => result(id, hello.clone()),
        _ => error(id, -32601, "method not found"),
    }
}
fn strip_denied(mcp: &Mcp, list: &mut Value) {
    if let Some(tools) = list.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|tool| match tool.get("name").and_then(Value::as_str) {
            Some(name) => !denied(&mcp.deny, name),
            None => true,
        });
    }
}
fn initialize(mcp: &Mcp, hello: &Value, message: &Value) -> Value {
    if !july(hello) {
        return hello.clone();
    }
    json!({
        "protocolVersion": message.pointer("/params/protocolVersion").cloned().unwrap_or(Value::Null),
        "capabilities": hello.get("capabilities").cloned().unwrap_or_else(|| json!({"tools": {}})),
        "serverInfo": hello.get("serverInfo").cloned().unwrap_or_else(|| json!({"name": mcp.name, "version": "0"})),
    })
}
fn result(id: Value, value: Value) -> Reply {
    Reply::Json(json!({"jsonrpc": "2.0", "id": id, "result": value}))
}
fn error(id: Value, code: i64, message: &str) -> Reply {
    Reply::Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
}
fn fail_reason(fail: &Fail) -> &'static str {
    match fail {
        Fail::Start(_) => "start",
        Fail::Busy => "busy",
        Fail::Unknown => "unknown",
        Fail::Timeout => "timeout",
        Fail::Cancelled => "cancelled",
    }
}
fn fail_reply(id: Value, fail: Fail) -> Reply {
    match fail {
        Fail::Start(message) => error(id, -32000, &message),
        Fail::Busy => error(id, -32000, "busy"),
        Fail::Unknown => error(
            id,
            -32000,
            "the server died; the outcome of this call is unknown",
        ),
        Fail::Timeout => error(id, -32000, "timed out"),
        Fail::Cancelled => error(id, -32000, "cancelled"),
    }
}
