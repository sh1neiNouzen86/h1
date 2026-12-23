//! Past agent sessions in the log store: list them from run indexes,
//! restore one into its agent's folder and reopen it.
use crate::logs::{self, Restored};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

type R<T> = Result<T, String>;
const AGENTS: [&str; 5] = ["claude-code", "codex", "pi", "grok", "antigravity"];

pub struct Session {
    pub agent: String,
    pub id: String,
    pub size: u64,
    pub folder: String,
    files: Vec<(String, String, u64)>,
    main: (String, String),
}

fn refuse_unit() -> R<()> {
    if std::env::var_os("H1_UNIT").is_some() {
        return Err("not allowed from a unit".into());
    }
    Ok(())
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// The agent a run holds, from its name: `sessions-...-<agent>`.
fn agent_of(run: &str) -> Option<&'static str> {
    if !run.starts_with("sessions-") || run.ends_with("-memory") || run.ends_with("-opencode") {
        return None;
    }
    AGENTS
        .iter()
        .copied()
        .find(|a| run.ends_with(&format!("-{a}")))
}

fn percent(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (i + 2 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) if bytes[i] == b'%' => {
                out.push(b);
                i += 3;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The session id and folder one entry belongs to, if it is a session file.
fn session_of(agent: &str, name: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = name.split('/').collect();
    let tail_uuid = |file: &str| {
        let id = file.get(file.len().checked_sub(36)?..)?;
        is_uuid(id).then(|| id.to_owned())
    };
    match agent {
        "claude-code" if parts.len() == 2 => {
            let id = parts[1].strip_suffix(".jsonl")?;
            is_uuid(id).then(|| (id.to_owned(), parts[0].to_owned()))
        }
        "codex" if parts.len() == 5 && parts[0] == "sessions" => {
            let file = parts[4].strip_suffix(".zst").unwrap_or(parts[4]);
            let file = file.strip_suffix(".jsonl")?;
            file.starts_with("rollout-").then_some(())?;
            tail_uuid(file).map(|id| (id, "-".into()))
        }
        "pi" if parts.len() == 2 => {
            let folder = parts[0].strip_prefix("--")?.strip_suffix("--")?;
            let file = parts[1].strip_suffix(".jsonl")?;
            tail_uuid(file).map(|id| (id, folder.to_owned()))
        }
        "grok" if parts.len() >= 3 && is_uuid(parts[1]) => {
            Some((parts[1].to_owned(), percent(parts[0])))
        }
        "antigravity"
            if parts.len() >= 4
                && parts[0] == "antigravity-cli"
                && parts[1] == "brain"
                && is_uuid(parts[2]) =>
        {
            Some((parts[2].to_owned(), "-".into()))
        }
        _ => None,
    }
}

/// Every session in the store, oldest run first. Indexes only.
fn collect() -> R<Vec<Session>> {
    let mut out: Vec<Session> = Vec::new();
    for (run, index) in logs::indexes(|run| agent_of(run).is_some())? {
        let Some(agent) = agent_of(&run) else {
            continue;
        };
        let mut groups: BTreeMap<(String, String), Session> = BTreeMap::new();
        for entry in &index.entries {
            let Some((id, folder)) = session_of(agent, &entry.name) else {
                continue;
            };
            let id = id.to_lowercase();
            let s = groups
                .entry((id.clone(), folder.clone()))
                .or_insert_with(|| Session {
                    agent: agent.to_owned(),
                    id,
                    size: 0,
                    folder,
                    files: Vec::new(),
                    main: (String::new(), String::new()),
                });
            s.files.push((run.clone(), entry.name.clone(), entry.size));
        }
        for (_, mut s) in groups {
            // One line per session: a newer run replaces the files it
            // holds again, older files it does not hold stay.
            if let Some(at) = out.iter().position(|o| o.agent == s.agent && o.id == s.id) {
                let mut merged = out.remove(at);
                for file in s.files.drain(..) {
                    match merged.files.iter_mut().find(|f| f.1 == file.1) {
                        Some(old) => *old = file,
                        None => merged.files.push(file),
                    }
                }
                merged.folder = s.folder;
                s = merged;
            }
            s.size = s.files.iter().map(|f| f.2).sum();
            // The file to read a cwd from: the shallowest transcript.
            s.main = s
                .files
                .iter()
                .filter(|f| f.1.ends_with(".jsonl") || f.1.ends_with(".jsonl.zst"))
                .min_by_key(|f| f.1.matches('/').count())
                .map(|f| (f.0.clone(), f.1.clone()))
                .unwrap_or_else(|| (s.files[0].0.clone(), s.files[0].1.clone()));
            out.push(s);
        }
    }
    Ok(out)
}

pub fn list(word: Option<&str>, agent: Option<&str>) -> R<Vec<String>> {
    refuse_unit()?;
    let word = word.map(str::to_lowercase);
    Ok(collect()?
        .iter()
        .filter(|s| agent.is_none_or(|a| a == s.agent))
        .filter(|s| {
            word.as_ref().is_none_or(|w| {
                s.agent.contains(w) || s.id.contains(w) || s.folder.to_lowercase().contains(w)
            })
        })
        .map(|s| format!("{:<12} {}  {:>10}  {}", s.agent, s.id, s.size, s.folder))
        .collect())
}

fn root(agent: &str, home: &Path) -> PathBuf {
    match agent {
        "claude-code" => home.join(".claude/projects"),
        "codex" => home.join(".codex"),
        "pi" => home.join(".pi/agent/sessions"),
        "grok" => home.join(".grok/sessions"),
        _ => home.join(".gemini"),
    }
}

fn command(s: &Session, root: &Path) -> Vec<String> {
    match s.agent.as_str() {
        "claude-code" => vec!["claude".into(), "--resume".into(), s.id.clone()],
        "codex" => vec!["codex".into(), "resume".into(), s.id.clone()],
        "pi" => vec![
            "pi".into(),
            "--session".into(),
            root.join(&s.main.1).display().to_string(),
        ],
        "grok" => vec!["grok".into(), "--resume".into(), s.id.clone()],
        _ => vec!["agy".into(), "--conversation".into(), s.id.clone()],
    }
}

fn find_cwd(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => map
            .get("cwd")
            .and_then(|c| c.as_str())
            .map(str::to_owned)
            .or_else(|| map.values().find_map(find_cwd)),
        serde_json::Value::Array(items) => items.iter().find_map(find_cwd),
        _ => None,
    }
}

/// The start of a zstd file, as much as a cut-off head gives.
fn decode_zst(data: &[u8]) -> Vec<u8> {
    let Ok(mut decoder) = zstd::stream::Decoder::new(data) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match decoder.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.len() >= 262_144 {
                    break;
                }
            }
        }
    }
    out
}

/// Where the session ran, from the first lines of its file.
fn cwd_of(s: &Session) -> Option<PathBuf> {
    let head = logs::head_run(&s.main.0, &s.main.1, 262_144).ok()?;
    let head = if s.main.1.ends_with(".zst") {
        decode_zst(&head)
    } else {
        head
    };
    String::from_utf8_lossy(&head)
        .lines()
        .take(100)
        .filter_map(|line| serde_json::from_str(line).ok())
        .find_map(|value| find_cwd(&value))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

/// Restore the session `id` names (a unique prefix of 8+ chars), then run
/// its agent there, replacing this process. With `print`, restore and
/// return the folder and command instead.
pub fn resume(id: &str, print: bool) -> R<Option<String>> {
    refuse_unit()?;
    if id.chars().count() < 8 {
        return Err(format!(
            "give at least 8 characters of the session id, not {id}"
        ));
    }
    let all = collect()?;
    let want = id.to_lowercase();
    let matches: Vec<&Session> = all.iter().filter(|s| s.id.starts_with(&want)).collect();
    let s = match matches.as_slice() {
        [one] => *one,
        [] => return Err(format!("no session matches {id}")),
        many => {
            let lines: Vec<String> = many
                .iter()
                .map(|s| format!("{}  {}  {}", s.agent, s.id, s.folder))
                .collect();
            return Err(format!(
                "{id} matches more than one session:\n{}",
                lines.join("\n")
            ));
        }
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is not set")?;
    let root = root(&s.agent, &home);
    let mut notes = Vec::new();
    for (run, file, _) in &s.files {
        if let Restored::Different = logs::restore_one(run, file, &root)? {
            notes.push(format!(
                "left alone (differs): {}",
                root.join(file).display()
            ));
        }
    }
    let folder =
        cwd_of(s).unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| home.clone()));
    let cmd = command(s, &root);
    if print {
        notes.push(folder.display().to_string());
        notes.push(cmd.join(" "));
        return Ok(Some(notes.join("\n")));
    }
    for note in &notes {
        eprintln!("h1: {note}");
    }
    let err = Command::new(&cmd[0])
        .args(&cmd[1..])
        .current_dir(&folder)
        .exec();
    Err(format!("cannot run {}: {err}", cmd[0]))
}
