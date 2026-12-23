//! Usage the tools themselves hand out: status line JSON and Claude Code's
//! OpenTelemetry export. Nothing here reads a credential, calls a network
//! service of its own, or keeps prompt, response or tool text.

use crate::tracker;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const MAX_STATUSLINE: usize = 256 * 1024;
const MAX_SNAPSHOTS: usize = 200;
const MAX_TEXT: usize = 120;

fn empty_obj() -> Value {
    Value::Object(Map::new())
}

/// The newest status line snapshot of one session, allowlisted fields only.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub session_id: String,
    pub kind: String,
    pub seen_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default = "empty_obj")]
    pub cost: Value,
    #[serde(default = "empty_obj")]
    pub context_window: Value,
    #[serde(default = "empty_obj")]
    pub prompt_cache: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_percentage: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_added: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_removed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<u64>,
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn at<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(value, |v, key| v.get(*key))
}

fn string_at(value: &Value, keys: &[&str]) -> Option<String> {
    at(value, keys)
        .and_then(Value::as_str)
        .map(clean)
        .filter(|s| !s.is_empty())
}

fn f64_at(value: &Value, keys: &[&str]) -> Option<f64> {
    at(value, keys)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
}

fn u64_at(value: &Value, keys: &[&str]) -> Option<u64> {
    let n = f64_at(value, keys)?;
    (n >= 0.0).then_some(n.round() as u64)
}

/// Keep only numbers and booleans under a block: no text can ride along.
fn numbers_only(value: &Value, depth: usize) -> Value {
    match value {
        Value::Number(_) | Value::Bool(_) => value.clone(),
        Value::Object(map) if depth < 3 => {
            let mut out = Map::new();
            for (key, item) in map.iter().take(32) {
                let kept = numbers_only(item, depth + 1);
                if !kept.is_null() {
                    out.insert(clean(key), kept);
                }
            }
            Value::Object(out)
        }
        Value::Array(items) if depth < 3 => Value::Array(
            items
                .iter()
                .take(32)
                .map(|item| numbers_only(item, depth + 1))
                .filter(|item| !item.is_null())
                .collect(),
        ),
        _ => Value::Null,
    }
}

fn block(value: &Value, key: &str) -> Value {
    match numbers_only(&value[key], 0) {
        kept @ Value::Object(_) => kept,
        _ => empty_obj(),
    }
}

fn basename(text: &str) -> String {
    text.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .map(clean)
        .unwrap_or_default()
}

/// The Claude account label: the config folder's name, never an identity.
pub fn account_label() -> String {
    std::env::var("CLAUDE_CONFIG_DIR")
        .map(|dir| basename(&dir))
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "default".into())
}

fn reset_of(value: &Value) -> Option<Value> {
    ["resets_at", "reset_time", "reset_at"]
        .iter()
        .find_map(|key| value.get(*key))
        .filter(|reset| reset.is_number() || reset.as_str().is_some_and(|s| !s.is_empty()))
        .cloned()
}

fn record(
    service: &str,
    account: &str,
    measure: &str,
    used: u64,
    limit: u64,
    reset: Option<Value>,
    source: &str,
) -> Value {
    let mut one = json!({
        "service": service,
        "account": account,
        "measure": clean(measure),
        "used": used,
        "limit": limit,
        "source": source,
    });
    if let Some(reset) = reset {
        one["resets_at"] = reset;
    }
    one
}

fn percent_used(pct: f64) -> u64 {
    pct.clamp(0.0, 10_000.0).round() as u64
}

/// Limit records for the tracker's existing `report` operation.
pub fn limit_records(kind: &str, value: &Value, account: &str) -> Vec<Value> {
    let mut out = Vec::new();
    if kind == "claude" {
        for (key, measure) in [("five_hour", "five_hour"), ("seven_day", "seven_day")] {
            let one = &value["rate_limits"][key];
            if let Some(pct) = f64_at(one, &["used_percentage"]) {
                out.push(record(
                    "claude-code",
                    account,
                    measure,
                    percent_used(pct),
                    100,
                    reset_of(one),
                    "claude statusline",
                ));
            }
        }
        let spend = &value["rate_limits"]["spend_limit"];
        if let (Some(used), Some(limit)) =
            (f64_at(spend, &["used_usd"]), f64_at(spend, &["limit_usd"]))
            && used >= 0.0
            && limit > 0.0
        {
            out.push(record(
                "claude-code",
                account,
                "spend_limit_cents",
                (used * 100.0).round() as u64,
                (limit * 100.0).round() as u64,
                reset_of(spend),
                "claude statusline",
            ));
        }
    } else {
        let buckets: Vec<(String, &Value)> = match &value["quota"] {
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let name = ["name", "bucket", "id", "model", "group", "label"]
                        .iter()
                        .find_map(|key| string_at(item, &[key]))
                        .unwrap_or_else(|| format!("quota {}", i + 1));
                    (name, item)
                })
                .collect(),
            Value::Object(map) => map.iter().map(|(k, v)| (clean(k), v)).collect(),
            _ => Vec::new(),
        };
        for (name, bucket) in buckets.into_iter().take(32) {
            let Some(left) = f64_at(bucket, &["remaining_fraction"]) else {
                continue;
            };
            let left = if left > 1.0 && left <= 100.0 {
                left / 100.0
            } else {
                left
            };
            if !(0.0..=1.0).contains(&left) || name.is_empty() {
                continue;
            }
            out.push(record(
                "antigravity",
                "default",
                &name,
                percent_used((1.0 - left) * 100.0),
                100,
                reset_of(bucket),
                "agy statusline",
            ));
        }
    }
    out
}
fn count_of(value: &Value) -> Option<u64> {
    match value {
        Value::Number(_) => value
            .as_f64()
            .filter(|n| *n >= 0.0)
            .map(|n| n.round() as u64),
        Value::Array(items) => Some(items.len() as u64),
        Value::Object(map) => Some(map.len() as u64),
        _ => None,
    }
}

/// One snapshot from status line JSON, allowlisted fields only.
pub fn snapshot_of(kind: &str, value: &Value, now: u64) -> Snapshot {
    let model = string_at(value, &["model"])
        .or_else(|| string_at(value, &["model", "display_name"]))
        .or_else(|| string_at(value, &["model", "id"]))
        .or_else(|| string_at(value, &["model", "name"]))
        .or_else(|| string_at(value, &["model_name"]));
    let effort = string_at(value, &["effort"])
        .or_else(|| string_at(value, &["effort", "level"]))
        .or_else(|| string_at(value, &["effort", "name"]))
        .or_else(|| string_at(value, &["reasoning_effort"]));
    let workspace = string_at(value, &["workspace", "current_dir"])
        .or_else(|| string_at(value, &["workspace", "project_dir"]))
        .or_else(|| string_at(value, &["workspace"]))
        .or_else(|| string_at(value, &["cwd"]))
        .or_else(|| string_at(value, &["workspace_folder"]))
        .map(|dir| basename(&dir))
        .filter(|name| !name.is_empty());
    let context_used_percentage = f64_at(value, &["context_window", "used_percentage"])
        .or_else(|| f64_at(value, &["context_used_percentage"]))
        .or_else(|| {
            f64_at(value, &["context_window", "remaining_percentage"])
                .map(|left| (100.0 - left).clamp(0.0, 100.0))
        });
    let subagents = ["subagents", "subagent_count", "subagents_count"]
        .iter()
        .find_map(|key| value.get(*key).and_then(count_of));
    Snapshot {
        session_id: string_at(value, &["session_id"])
            .or_else(|| string_at(value, &["sessionId"]))
            .unwrap_or_else(|| format!("unknown-{kind}")),
        kind: kind.to_owned(),
        seen_at: now,
        model,
        effort,
        workspace,
        version: string_at(value, &["version"]),
        cost: block(value, "cost"),
        context_window: block(value, "context_window"),
        prompt_cache: block(value, "prompt_cache"),
        total_cost_usd: f64_at(value, &["cost", "total_cost_usd"])
            .or_else(|| f64_at(value, &["total_cost_usd"])),
        context_used_percentage,
        lines_added: u64_at(value, &["cost", "total_lines_added"])
            .or_else(|| u64_at(value, &["lines_added"])),
        lines_removed: u64_at(value, &["cost", "total_lines_removed"])
            .or_else(|| u64_at(value, &["lines_removed"])),
        duration_ms: u64_at(value, &["cost", "total_duration_ms"])
            .or_else(|| u64_at(value, &["duration_ms"])),
        api_duration_ms: u64_at(value, &["cost", "total_api_duration_ms"])
            .or_else(|| u64_at(value, &["api_duration_ms"])),
        agent_state: string_at(value, &["agent_state"])
            .or_else(|| string_at(value, &["agent_state", "state"]))
            .or_else(|| string_at(value, &["agent_state", "status"])),
        subagents,
    }
}

pub fn usage_dir(home: &Path) -> PathBuf {
    home.join("usage")
}

fn sessions_path(home: &Path) -> PathBuf {
    usage_dir(home).join("sessions.json")
}

pub fn load_snapshots(home: &Path) -> Vec<Snapshot> {
    let mut all: Vec<Snapshot> = fs::read(sessions_path(home))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    all.sort_by_key(|one| one.seen_at);
    all
}

struct FileLock(PathBuf);

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn lock_usage(dir: &Path) -> Option<FileLock> {
    let path = dir.join("sessions.lock");
    for _ in 0..100 {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Some(FileLock(path)),
            Err(_) => {
                let stale = fs::metadata(&path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|at| at.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(10));
                if stale {
                    let _ = fs::remove_file(&path);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    None
}

fn save_snapshot(home: &Path, snapshot: Snapshot) -> Result<(), String> {
    let dir = usage_dir(home);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let _lock = lock_usage(&dir);
    let mut all = load_snapshots(home);
    all.retain(|one| one.session_id != snapshot.session_id);
    all.push(snapshot);
    all.sort_by_key(|one| one.seen_at);
    if all.len() > MAX_SNAPSHOTS {
        all.drain(..all.len() - MAX_SNAPSHOTS);
    }
    let path = sessions_path(home);
    let tmp = dir.join(format!("sessions.json.new-{}", std::process::id()));
    let text = serde_json::to_vec(&all).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn pct(v: Option<f64>) -> Option<String> {
    v.map(|n| format!("{:.0}%", n))
}

pub fn status_line(kind: &str, value: &Value, snap: &Snapshot) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(m) = &snap.model {
        parts.push(m.clone());
    }
    if let Some(p) = pct(snap.context_used_percentage) {
        parts.push(format!("ctx {p}"));
    }
    if kind == "claude" {
        for (key, label) in [("five_hour", "5h"), ("seven_day", "7d")] {
            if let Some(p) = pct(f64_at(&value["rate_limits"][key], &["used_percentage"])) {
                parts.push(format!("{label} {p}"));
            }
        }
        let spend = &value["rate_limits"]["spend_limit"];
        if let (Some(u), Some(l)) = (f64_at(spend, &["used_usd"]), f64_at(spend, &["limit_usd"])) {
            parts.push(format!("spend ${u:.2}/${l:.2}"));
        }
    } else {
        for rec in limit_records(kind, value, "default").into_iter().take(4) {
            if let (Some(m), Some(u)) = (rec["measure"].as_str(), rec["used"].as_u64()) {
                parts.push(format!("{m} {u}% used"));
            }
        }
        if let Some(s) = &snap.agent_state {
            parts.push(s.clone());
        }
        if let Some(n) = snap.subagents {
            parts.push(format!("{n} subagents"));
        }
    }
    if let Some(c) = snap.total_cost_usd {
        parts.push(format!("${c:.2}"));
    }
    parts.join(" | ")
}

fn run_then(cmd: &str, input: &[u8]) -> Option<String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let out = child.wait_with_output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

/// Status line entry: never fails the caller.
pub fn statusline(home: &Path, kind: &str, then: Option<&str>) {
    let mut input = Vec::new();
    let _ = std::io::stdin()
        .take(MAX_STATUSLINE as u64 + 1)
        .read_to_end(&mut input);
    if input.len() > MAX_STATUSLINE {
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&input) else {
        return;
    };
    if !value.is_object() {
        return;
    }
    let snap = snapshot_of(kind, &value, tracker::now());
    let _ = save_snapshot(home, snap.clone());
    let account = if kind == "claude" {
        account_label()
    } else {
        "default".into()
    };
    for rec in limit_records(kind, &value, &account) {
        let _ = tracker::ask(home, &json!({"op": "report", "record": rec}));
    }
    match then.and_then(|cmd| run_then(cmd, &input)) {
        Some(text) if !text.is_empty() => println!("{text}"),
        _ => {
            let line = status_line(kind, &value, &snap);
            if !line.is_empty() {
                println!("{line}");
            }
        }
    }
}

pub fn sessions_text(home: &Path) -> String {
    let all = load_snapshots(home);
    if all.is_empty() {
        return "no usage sessions yet\n".into();
    }
    let mut out = String::from("kind session model ctx% cost lines dur\n");
    let (mut cost, mut added, mut removed) = (0.0f64, 0u64, 0u64);
    for s in &all {
        cost += s.total_cost_usd.unwrap_or(0.0);
        added += s.lines_added.unwrap_or(0);
        removed += s.lines_removed.unwrap_or(0);
        out.push_str(&format!(
            "{} {} {} {} {} +{}/-{} {}ms\n",
            s.kind,
            s.session_id.chars().take(12).collect::<String>(),
            s.model.as_deref().unwrap_or("-"),
            s.context_used_percentage
                .map_or("-".into(), |n| format!("{n:.0}")),
            s.total_cost_usd.map_or("-".into(), |n| format!("${n:.2}")),
            s.lines_added.unwrap_or(0),
            s.lines_removed.unwrap_or(0),
            s.duration_ms.unwrap_or(0)
        ));
    }
    out.push_str(&format!(
        "total {} sessions ${cost:.2} +{added}/-{removed}\n",
        all.len()
    ));
    out
}

pub fn sessions_json(home: &Path) -> String {
    serde_json::to_string_pretty(&load_snapshots(home)).unwrap_or_else(|_| "[]".into())
}

use std::collections::BTreeMap;
use std::io::BufRead;
use std::net::{TcpListener, TcpStream};

const MAX_BODY: usize = 1024 * 1024;
const KEEP_ATTRS: [&str; 5] = ["model", "type", "tool_name", "decision", "language"];

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Telemetry {
    #[serde(default)]
    pub metrics: BTreeMap<String, f64>,
    #[serde(default)]
    pub events: BTreeMap<String, u64>,
    #[serde(default)]
    pub updated_at: u64,
}

fn telemetry_path(home: &Path) -> PathBuf {
    usage_dir(home).join("telemetry.json")
}

pub fn load_telemetry(home: &Path) -> Telemetry {
    fs::read(telemetry_path(home))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_telemetry(home: &Path, t: &Telemetry) -> Result<(), String> {
    let dir = usage_dir(home);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let tmp = dir.join(format!("telemetry.json.new-{}", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(t).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, telemetry_path(home)).map_err(|e| e.to_string())
}

fn attr_text(attrs: &Value, key: &str) -> Option<String> {
    attrs
        .as_array()?
        .iter()
        .find(|a| a["key"] == key)
        .and_then(|a| {
            let v = &a["value"];
            v["stringValue"]
                .as_str()
                .map(clean)
                .or_else(|| v["boolValue"].as_bool().map(|b| b.to_string()))
                .or_else(|| v["intValue"].as_str().map(clean))
                .or_else(|| v["intValue"].as_i64().map(|n| n.to_string()))
        })
        .filter(|s| !s.is_empty())
}

fn key_with(name: &str, attrs: &Value, keep: &[&str]) -> String {
    let mut key = clean(name);
    for k in keep {
        if let Some(v) = attr_text(attrs, k) {
            key.push_str(&format!(" {k}={v}"));
        }
    }
    key
}

fn point_value(p: &Value) -> Option<f64> {
    p["asDouble"]
        .as_f64()
        .or_else(|| p["asInt"].as_str().and_then(|s| s.parse().ok()))
        .or_else(|| p["asInt"].as_f64())
        .filter(|n| n.is_finite())
}

/// Add OTLP/JSON metrics; only claude_code.* names and allowlisted attributes.
pub fn ingest_metrics(t: &mut Telemetry, value: &Value) {
    for rm in value["resourceMetrics"].as_array().into_iter().flatten() {
        for sm in rm["scopeMetrics"].as_array().into_iter().flatten() {
            for m in sm["metrics"].as_array().into_iter().flatten() {
                let Some(name) = m["name"].as_str().filter(|n| n.starts_with("claude_code."))
                else {
                    continue;
                };
                for kind in ["sum", "gauge"] {
                    for p in m[kind]["dataPoints"].as_array().into_iter().flatten() {
                        if let Some(n) = point_value(p) {
                            *t.metrics
                                .entry(key_with(name, &p["attributes"], &KEEP_ATTRS))
                                .or_default() += n;
                        }
                    }
                }
                for p in m["histogram"]["dataPoints"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let base = key_with(name, &p["attributes"], &KEEP_ATTRS);
                    if let Some(n) = p["count"]
                        .as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .or_else(|| p["count"].as_f64())
                    {
                        *t.metrics.entry(format!("{base} count")).or_default() += n;
                    }
                    if let Some(n) = p["sum"].as_f64().filter(|n| n.is_finite()) {
                        *t.metrics.entry(format!("{base} sum")).or_default() += n;
                    }
                }
            }
        }
    }
    t.updated_at = tracker::now();
}

/// Count OTLP/JSON log events by name; bodies and other attributes are dropped.
pub fn ingest_logs(t: &mut Telemetry, value: &Value) {
    for rl in value["resourceLogs"].as_array().into_iter().flatten() {
        for sl in rl["scopeLogs"].as_array().into_iter().flatten() {
            for rec in sl["logRecords"].as_array().into_iter().flatten() {
                let attrs = &rec["attributes"];
                let name = attr_text(attrs, "event.name")
                    .or_else(|| attr_text(attrs, "event_name"))
                    .or_else(|| attr_text(attrs, "name"))
                    .unwrap_or_else(|| "event".into());
                let key = key_with(&name, attrs, &["tool_name", "success"]);
                *t.events.entry(key).or_default() += 1;
            }
        }
    }
    t.updated_at = tracker::now();
}

pub fn telemetry_text(home: &Path) -> String {
    let t = load_telemetry(home);
    if t.metrics.is_empty() && t.events.is_empty() {
        return "no telemetry yet\n".into();
    }
    let mut out = String::new();
    for (k, v) in &t.metrics {
        out.push_str(&format!("{k} {v}\n"));
    }
    for (k, v) in &t.events {
        out.push_str(&format!("event {k} {v}\n"));
    }
    out
}

fn handle_conn(home: &Path, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = std::io::BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut head = String::new();
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if head.is_empty() {
            head = line.trim().to_owned();
        }
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if head.len() > 16384 {
            return;
        }
    }
    let mut parts = head.split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (code, body) = if method != "POST" {
        (405, "{}")
    } else if path != "/v1/metrics" && path != "/v1/logs" {
        (404, "{}")
    } else if length > MAX_BODY {
        (413, "{}")
    } else {
        let mut buf = vec![0u8; length];
        if reader.read_exact(&mut buf).is_err() {
            return;
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&buf) {
            let dir = usage_dir(home);
            let _ = fs::create_dir_all(&dir);
            let _lock = lock_usage(&dir);
            let mut t = load_telemetry(home);
            if path == "/v1/metrics" {
                ingest_metrics(&mut t, &value);
            } else {
                ingest_logs(&mut t, &value);
            }
            let _ = save_telemetry(home, &t);
        }
        (200, "{}")
    };
    let reply = format!(
        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
}

/// OTLP/JSON receiver on loopback only.
pub fn listen(home: &Path, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    println!("usage telemetry on http://127.0.0.1:{port} (/v1/metrics, /v1/logs)");
    for stream in listener.incoming().flatten() {
        handle_conn(home, stream);
    }
    Ok(())
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

pub fn default_settings(kind: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is not set")?;
    Ok(if kind == "claude" {
        home.join(".claude/settings.json")
    } else {
        home.join(".gemini/antigravity-cli/settings.json")
    })
}

/// Add the status line (and Claude telemetry env) to a settings file.
pub fn install(kind: &str, settings: Option<&Path>, dry_run: bool) -> Result<String, String> {
    if std::env::var_os("H1_UNIT").is_some() {
        return Err("usage install is not for units".into());
    }
    let path = match settings {
        Some(p) => p.to_path_buf(),
        None => default_settings(kind)?,
    };
    let old_text = fs::read_to_string(&path).unwrap_or_default();
    let mut root: Value = if old_text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&old_text).map_err(|e| format!("{}: {e}", path.display()))?
    };
    let obj = root
        .as_object_mut()
        .ok_or("settings root is not an object")?;
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "h1".into());
    let ours = format!("{} usage statusline {kind}", shell_quote(&exe));
    let mut notes: Vec<String> = Vec::new();
    let existing = obj
        .get("statusLine")
        .and_then(|s| s["command"].as_str())
        .map(str::to_owned);
    let command = match existing {
        Some(cmd) if cmd.contains(&format!("usage statusline {kind}")) => {
            notes.push("statusLine already ours, kept".into());
            cmd
        }
        Some(cmd) if !cmd.trim().is_empty() => {
            notes.push("existing statusLine chained with --then".into());
            format!("{ours} --then {}", shell_quote(&cmd))
        }
        _ => ours,
    };
    let mut line = obj
        .get("statusLine")
        .cloned()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    line["type"] = json!("command");
    line["command"] = json!(command);
    obj.insert("statusLine".into(), line);
    if kind == "claude" {
        let env = obj.entry("env").or_insert_with(|| json!({}));
        let env = env.as_object_mut().ok_or("settings env is not an object")?;
        for (k, v) in [
            ("CLAUDE_CODE_ENABLE_TELEMETRY", "1"),
            ("OTEL_METRICS_EXPORTER", "otlp"),
            ("OTEL_LOGS_EXPORTER", "otlp"),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318"),
        ] {
            match env.get(k) {
                Some(have) if have.as_str() != Some(v) => {
                    notes.push(format!("env {k} already set, kept as is"))
                }
                Some(_) => {}
                None => {
                    env.insert(k.into(), json!(v));
                }
            }
        }
    }
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())? + "\n";
    if dry_run {
        return Ok(format!(
            "dry run, would write {}:\n{text}{}",
            path.display(),
            notes
                .iter()
                .map(|n| format!("note: {n}\n"))
                .collect::<String>()
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if path.exists() {
        let mut bak = path.as_os_str().to_owned();
        bak.push(".h1-bak");
        fs::copy(&path, PathBuf::from(bak)).map_err(|e| e.to_string())?;
        notes.push("backup written with .h1-bak suffix".into());
    }
    fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(format!(
        "installed {kind} status line in {}\n{}",
        path.display(),
        notes
            .iter()
            .map(|n| format!("note: {n}\n"))
            .collect::<String>()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claude_limits_and_allowlist() {
        let v = json!({"session_id":"s1","email":"a@b.c","model":{"display_name":"Opus"},
            "workspace":{"current_dir":"/home/x/proj"},"cost":{"total_cost_usd":1.5,"total_lines_added":3},
            "context_window":{"used_percentage":42.0},
            "rate_limits":{"five_hour":{"used_percentage":30.0,"resets_at":1893456000},
            "seven_day":{"used_percentage":10.0},"spend_limit":{"used_usd":2.5,"limit_usd":10.0}}});
        let recs = limit_records("claude", &v, "default");
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[0]["used"], 30);
        assert_eq!(recs[2]["measure"], "spend_limit_cents");
        assert_eq!(recs[2]["used"], 250);
        let snap = snapshot_of("claude", &v, 7);
        assert_eq!(snap.workspace.as_deref(), Some("proj"));
        assert!(!serde_json::to_string(&snap).unwrap().contains("a@b.c"));
        assert!(status_line("claude", &v, &snap).contains("ctx 42%"));
    }
    #[test]
    fn agy_quota() {
        let v = json!({"session_id":"a1","agent_state":"working","subagents":[{},{}],
            "quota":[{"name":"gemini","remaining_fraction":0.25,"reset_time":"2027-01-01T00:00:00Z"}]});
        let recs = limit_records("agy", &v, "default");
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0]["used"], 75);
        assert_eq!(snapshot_of("agy", &v, 7).subagents, Some(2));
    }
    #[test]
    fn telemetry_drops_the_rest() {
        let mut t = Telemetry::default();
        ingest_metrics(
            &mut t,
            &json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[
                {"name":"claude_code.token.usage","sum":{"dataPoints":[{"asInt":"12","attributes":[
                    {"key":"model","value":{"stringValue":"opus"}},
                    {"key":"user.email","value":{"stringValue":"a@b.c"}}]}]}},
                {"name":"other.metric","sum":{"dataPoints":[{"asDouble":9.0}]}}
            ]}]}]}),
        );
        assert_eq!(t.metrics.len(), 1);
        assert_eq!(t.metrics.values().next(), Some(&12.0));
        ingest_logs(
            &mut t,
            &json!({"resourceLogs":[{"scopeLogs":[{"logRecords":[
            {"body":{"stringValue":"secret prompt"},"attributes":[
                {"key":"event.name","value":{"stringValue":"tool_result"}},
                {"key":"tool_name","value":{"stringValue":"Bash"}},
                {"key":"success","value":{"boolValue":true}},
                {"key":"prompt","value":{"stringValue":"secret"}}]}]}]}]}),
        );
        let text = serde_json::to_string(&t).unwrap();
        assert!(!text.contains("secret") && !text.contains("a@b.c"));
        assert_eq!(t.events.values().next(), Some(&1));
    }
    #[test]
    fn install_preserves_and_chains() {
        let dir =
            std::env::temp_dir().join(format!("h1-u1-{}-{}", std::process::id(), tracker::now()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, "{\"theme\":\"dark\",\"statusLine\":{\"type\":\"command\",\"command\":\"my-line\"},\"env\":{\"OTEL_METRICS_EXPORTER\":\"console\"}}").unwrap();
        let out = install("claude", Some(&path), false).unwrap();
        assert!(out.contains("chained") && out.contains("kept as is"));
        let root: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["theme"], "dark");
        assert_eq!(root["env"]["OTEL_METRICS_EXPORTER"], "console");
        assert_eq!(
            root["env"]["OTEL_EXPORTER_OTLP_ENDPOINT"],
            "http://127.0.0.1:4318"
        );
        assert!(
            root["statusLine"]["command"]
                .as_str()
                .unwrap()
                .contains("--then 'my-line'")
        );
        assert!(dir.join("settings.json.h1-bak").exists());
        let dry = install("agy", Some(&dir.join("agy.json")), true).unwrap();
        assert!(dry.contains("dry run") && !dir.join("agy.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
