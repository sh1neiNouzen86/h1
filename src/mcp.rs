//! Which pool copy answers a unit's request, and what the pool answers itself.

use crate::env::Vars;
use crate::plan::{Mcp, Share};
use crate::pool::{Fail, Server, Spec};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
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
    slots: Mutex<HashMap<(String, Option<String>), Slot>>,
    hellos: Mutex<HashMap<String, Value>>,
    lists: Mutex<HashMap<String, Value>>,
}
impl Pool {
    pub fn new(mcps: Vec<Mcp>, cwd: PathBuf, env: Vars) -> Self {
        Self {
            mcps,
            cwd,
            env,
            slots: Mutex::new(HashMap::new()),
            hellos: Mutex::new(HashMap::new()),
            lists: Mutex::new(HashMap::new()),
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
        if method.starts_with("notifications/") {
            return Reply::Accepted;
        }
        let method = method.to_owned();
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        if method == "ping" {
            return result(id, json!({}));
        }
        if method == "tools/call"
            && let Some(tool) = message.pointer("/params/name").and_then(Value::as_str)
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
        let server = match self.server(mcp, unit) {
            Ok(server) => server,
            Err(fail) => return fail_reply(id, fail),
        };
        match method.as_str() {
            "initialize" | "server/discover" => {
                let hello = server.hello().clone();
                lock(&self.hellos).insert(mcp.name.clone(), hello.clone());
                hello_reply(mcp, &hello, &message, id, &method)
            }
            _ => match server.call(message, Duration::from_secs(120), progress) {
                Ok(mut response) => {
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
                Err(fail) => fail_reply(id, fail),
            },
        }
    }
    pub fn drop_unit(&self, unit: &str) {
        lock(&self.slots).retain(|key, _| key.1.as_deref() != Some(unit));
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
                .is_some_and(|s| s.idle() > Duration::from_millis(mcp.idle_ms));
            if idle {
                let mut map = lock(&self.slots);
                let key = (name, None);
                if map.get(&key).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                    map.remove(&key);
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
    fn slot(&self, key: (String, Option<String>)) -> Slot {
        Arc::clone(lock(&self.slots).entry(key).or_default())
    }
    fn server(&self, mcp: &Mcp, unit: &str) -> Result<Arc<Server>, Fail> {
        match &mcp.share {
            Share::Scope => self.get_or_start(mcp, &self.slot((mcp.name.clone(), None))),
            Share::Unit => {
                self.get_or_start(mcp, &self.slot((mcp.name.clone(), Some(unit.to_owned()))))
            }
            Share::Auto => self.auto(mcp, unit),
        }
    }
    fn auto(&self, mcp: &Mcp, unit: &str) -> Result<Arc<Server>, Fail> {
        let shared = self.slot((mcp.name.clone(), None));
        if lock(&shared).as_ref().is_some_and(|s| july(s.hello())) {
            return self.get_or_start(mcp, &shared);
        }
        let own = self.slot((mcp.name.clone(), Some(unit.to_owned())));
        let server = self.get_or_start(mcp, &own)?;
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
    fn get_or_start(&self, mcp: &Mcp, slot: &Slot) -> Result<Arc<Server>, Fail> {
        let mut guard = lock(slot);
        if let Some(server) = guard.as_ref().filter(|s| s.alive()) {
            return Ok(Arc::clone(server));
        }
        if guard.is_some() {
            lock(&self.hellos).remove(&mcp.name);
            lock(&self.lists).remove(&mcp.name);
        }
        *guard = None;
        let mut env = self.env.clone();
        env.extend(mcp.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        let spec = Spec {
            run: mcp.run.clone(),
            env: env.into_iter().collect(),
            calls: usize::try_from(mcp.calls).unwrap_or(usize::MAX),
        };
        let server = Arc::new(Server::start(&spec, &self.cwd)?);
        *guard = Some(Arc::clone(&server));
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
    }
}
