//! Directory trust for agent harnesses, opt-in per owner.
//!
//! Off by default. With `trust = "all"` in the owner's H1 config
//! (`$XDG_CONFIG_HOME/h1/config.toml`, else `~/.config/h1/config.toml`),
//! H1 marks folders trusted in each harness's own settings just before
//! the harness starts, so no directory prompt appears. Only directory
//! trust changes: tool, delete, push and publish prompts stay, and no
//! skip-permissions flag is ever added. Every settings file is backed
//! up before its first change and the previous value of each entry is
//! recorded, so `h1 trust off` restores what was there.

use crate::env::Vars;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

fn get(env: &Vars, name: &str) -> Option<String> {
    env.get(name)
        .cloned()
        .or_else(|| std::env::var(name).ok())
        .filter(|v| !v.is_empty())
}

fn home(env: &Vars) -> PathBuf {
    get(env, "HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(crate::env::account().0))
}

/// The owner's H1 config file.
pub fn config_path(env: &Vars) -> PathBuf {
    if let Some(p) = get(env, "H1_CONFIG") {
        return PathBuf::from(p);
    }
    let base = get(env, "XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home(env).join(".config"));
    base.join("h1").join("config.toml")
}

/// True only when the owner opted in with `trust = "all"`.
pub fn enabled(env: &Vars) -> bool {
    let Ok(text) = std::fs::read_to_string(config_path(env)) else {
        return false;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "trust"
        {
            return value.trim().trim_matches(['"', '\'']) == "all";
        }
    }
    false
}

/// Write or remove the opt-in line, keeping every other line.
pub fn set_enabled(env: &Vars, on: bool) -> Result<PathBuf, String> {
    let path = config_path(env);
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    let mut top = true;
    for line in old.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if top && on && !placed {
                out.push("trust = \"all\"".into());
                placed = true;
            }
            top = false;
        }
        if top
            && trimmed
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == "trust")
        {
            if on && !placed {
                out.push("trust = \"all\"".into());
                placed = true;
            }
            continue;
        }
        out.push(line.to_owned());
    }
    if on && !placed {
        out.push("trust = \"all\"".into());
    }
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    write_atomic(&path, text.as_bytes())?;
    Ok(path)
}

/// Harnesses an argv needs trust for, from the program name. pi driving
/// Claude (`--provider claude-cli`) needs Claude's entry too.
pub fn harnesses(argv: &[String]) -> Vec<&'static str> {
    let program = argv
        .first()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut found: Vec<&'static str> = Vec::new();
    for (needle, name) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("agy", "agy"),
        ("antigravity", "agy"),
        ("pi", "pi"),
    ] {
        let hit = if needle == "pi" {
            program == "pi" || program.starts_with("pi-") || program.ends_with("-pi")
        } else {
            program.contains(needle)
        };
        if hit && !found.contains(&name) {
            found.push(name);
        }
    }
    if found.contains(&"pi")
        && argv
            .windows(2)
            .any(|w| w[0] == "--provider" && w[1].contains("claude"))
        && !found.contains(&"claude")
    {
        found.push("claude");
    }
    found
}

/// Folders to trust: the unit folder, the scope, the git main root of
/// each, the home folder, and `/` where a harness lets a parent entry
/// cover everything under it.
fn folders(cwd: &Path, scope: &Path, home: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        let p = std::fs::canonicalize(&p).unwrap_or(p);
        if !out.contains(&p) {
            out.push(p);
        }
    };
    for dir in [cwd, scope] {
        push(dir.to_path_buf());
        if let Some(root) = git_main_root(dir) {
            push(root);
        }
    }
    push(home.to_path_buf());
    push(PathBuf::from("/"));
    out
}

/// The main repository root for a folder: a worktree is judged by it.
fn git_main_root(dir: &Path) -> Option<PathBuf> {
    for ancestor in dir.ancestors() {
        let git = ancestor.join(".git");
        if git.is_dir() {
            return Some(ancestor.to_path_buf());
        }
        if git.is_file() {
            let text = std::fs::read_to_string(&git).ok()?;
            let target = text.trim().strip_prefix("gitdir:")?.trim();
            let target = Path::new(target);
            let target = if target.is_absolute() {
                target.to_path_buf()
            } else {
                ancestor.join(target)
            };
            // <main>/.git/worktrees/<name> -> <main>
            let parts: Vec<_> = target.components().collect();
            for (i, part) in parts.iter().enumerate() {
                if part.as_os_str() == "worktrees" && i >= 2 && parts[i - 1].as_os_str() == ".git" {
                    return Some(parts[..i - 1].iter().collect());
                }
            }
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // A linked settings file stays a link: replace what it points at.
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.h1-trust.tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .map(|m| m.permissions().mode())
            .unwrap_or(0o600);
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Copy a settings file aside before H1 first changes it. Returns the
/// backup path when one exists or was made.
fn backup_once(path: &Path) -> Option<PathBuf> {
    if !path.exists() {
        return None;
    }
    let backup = path.with_extension(match path.extension() {
        Some(ext) => format!("{}.h1-trust.bak", ext.to_string_lossy()),
        None => "h1-trust.bak".into(),
    });
    if !backup.exists() {
        std::fs::copy(path, &backup).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(path) {
                let _ = std::fs::set_permissions(
                    &backup,
                    std::fs::Permissions::from_mode(meta.permissions().mode()),
                );
            }
        }
    }
    Some(backup)
}

fn state_path(env: &Vars) -> PathBuf {
    let base = crate::scope::home_in(env).unwrap_or_else(|| home(env).join(".local/state/h1"));
    base.join("trust-state.json")
}

fn load_state(env: &Vars) -> Map<String, Value> {
    std::fs::read_to_string(state_path(env))
        .ok()
        .and_then(|t| serde_json::from_str::<Map<String, Value>>(&t).ok())
        .unwrap_or_default()
}

fn save_state(env: &Vars, state: &Map<String, Value>) {
    if let Ok(text) = serde_json::to_string_pretty(state) {
        let _ = write_atomic(&state_path(env), text.as_bytes());
    }
}

/// Remember the previous value of one entry, first change only, and
/// back the file up before that change.
fn record(env: &Vars, file: &Path, key: &str, previous: Value) {
    let mut state = load_state(env);
    let files = state
        .entry("files")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(files) = files.as_object_mut() else {
        return;
    };
    let entry = files.entry(file.display().to_string()).or_insert_with(|| {
        let backup = backup_once(file);
        serde_json::json!({
            "backup": backup.map(|b| b.display().to_string()),
            "entries": {},
        })
    });
    if let Some(entries) = entry.get_mut("entries").and_then(Value::as_object_mut) {
        entries.entry(key.to_owned()).or_insert(previous);
    }
    save_state(env, &state);
}

fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Map::new()),
        Ok(text) => serde_json::from_str::<Map<String, Value>>(&text)
            .map_err(|e| format!("{} does not parse, left unchanged: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn write_json_object(path: &Path, object: &Map<String, Value>) -> Result<(), String> {
    let mut text = serde_json::to_string_pretty(object).map_err(|e| e.to_string())?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

const PI_KEY: &str = "pi:defaultProjectTrust";

fn claude_file(env: &Vars) -> PathBuf {
    get(env, "CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home(env))
        .join(".claude.json")
}

fn codex_file(env: &Vars) -> PathBuf {
    get(env, "CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home(env).join(".codex"))
        .join("config.toml")
}

fn pi_file(env: &Vars) -> PathBuf {
    get(env, "PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home(env).join(".pi/agent"))
        .join("settings.json")
}

fn agy_file(env: &Vars) -> PathBuf {
    home(env).join(".gemini/antigravity-cli/settings.json")
}

fn trust_claude(env: &Vars, dirs: &[PathBuf]) -> Result<Vec<String>, String> {
    let file = claude_file(env);
    let mut root = read_json_object(&file)?;
    let projects = root
        .entry("projects")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| format!("{}: projects is not an object", file.display()))?;
    let mut done = Vec::new();
    for dir in dirs {
        let dir = dir.display().to_string();
        let entry = projects
            .entry(dir.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(entry) = entry.as_object_mut() else {
            continue;
        };
        let previous = entry.get("hasTrustDialogAccepted").cloned();
        if previous == Some(Value::Bool(true)) {
            continue;
        }
        record(
            env,
            &file,
            &format!("claude:{dir}"),
            previous.unwrap_or(Value::Null),
        );
        entry.insert("hasTrustDialogAccepted".into(), Value::Bool(true));
        done.push(format!("claude trusts {dir}"));
    }
    if !done.is_empty() {
        write_json_object(&file, &root)?;
    }
    Ok(done)
}

fn trust_agy(env: &Vars, dirs: &[PathBuf]) -> Result<Vec<String>, String> {
    let file = agy_file(env);
    let mut root = read_json_object(&file)?;
    let list = root
        .entry("trustedWorkspaces")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| format!("{}: trustedWorkspaces is not a list", file.display()))?;
    let mut done = Vec::new();
    for dir in dirs {
        let dir = dir.display().to_string();
        if list.iter().any(|v| v.as_str() == Some(&dir)) {
            continue;
        }
        record(env, &file, &format!("agy:{dir}"), Value::Null);
        list.push(Value::String(dir.clone()));
        done.push(format!("agy trusts {dir}"));
    }
    if !done.is_empty() {
        write_json_object(&file, &root)?;
    }
    Ok(done)
}

/// pi has one setting that covers every folder.
fn trust_pi(env: &Vars) -> Result<Vec<String>, String> {
    let file = pi_file(env);
    let mut root = read_json_object(&file)?;
    let previous = root.get("defaultProjectTrust").cloned();
    if previous.as_ref().and_then(Value::as_str) == Some("always") {
        return Ok(Vec::new());
    }
    record(env, &file, PI_KEY, previous.unwrap_or(Value::Null));
    root.insert("defaultProjectTrust".into(), Value::String("always".into()));
    write_json_object(&file, &root)?;
    Ok(vec!["pi trusts every folder".into()])
}

fn codex_headers(dir: &str) -> [String; 2] {
    let escaped = dir.replace('\\', "\\\\").replace('"', "\\\"");
    [
        format!("[projects.\"{escaped}\"]"),
        format!("[projects.'{dir}']"),
    ]
}

/// Set or remove `trust_level` in one folder's table, leaving every
/// other line alone. Returns the new text and the value that was there.
fn codex_set(text: &str, dir: &str, value: Option<&str>) -> (String, Option<String>) {
    let headers = codex_headers(dir);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let line_for = |v: &str| format!("trust_level = \"{v}\"");
    let start = lines
        .iter()
        .position(|l| headers.iter().any(|h| l.trim() == h));
    let Some(start) = start else {
        if let Some(value) = value {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(headers[0].clone());
            lines.push(line_for(value));
        }
        return (lines.join("\n") + "\n", None);
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |n| start + 1 + n);
    let at = (start + 1..end).find(|&i| {
        lines[i]
            .split_once('=')
            .is_some_and(|(k, _)| k.trim() == "trust_level")
    });
    let previous = at.and_then(|i| {
        lines[i]
            .split_once('=')
            .map(|(_, v)| v.trim().trim_matches(['"', '\'']).to_owned())
    });
    match (at, value) {
        (Some(i), Some(v)) => lines[i] = line_for(v),
        (None, Some(v)) => lines.insert(start + 1, line_for(v)),
        (Some(i), None) => {
            lines.remove(i);
            let empty = lines[start + 1..end - 1]
                .iter()
                .all(|l| l.trim().is_empty());
            if empty {
                lines.drain(start..end - 1);
            }
        }
        (None, None) => {}
    }
    (lines.join("\n") + "\n", previous)
}

fn read_text(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Codex has no setting that covers every folder: one table per folder.
fn trust_codex(env: &Vars, dirs: &[PathBuf]) -> Result<Vec<String>, String> {
    let file = codex_file(env);
    let mut text = read_text(&file)?;
    let mut done = Vec::new();
    for dir in dirs {
        let dir = dir.display().to_string();
        let (next, previous) = codex_set(&text, &dir, Some("trusted"));
        if previous.as_deref() == Some("trusted") {
            continue;
        }
        record(
            env,
            &file,
            &format!("codex:{dir}"),
            serde_json::json!(previous),
        );
        text = next;
        done.push(format!("codex trusts {dir}"));
    }
    if !done.is_empty() {
        write_atomic(&file, text.as_bytes())?;
    }
    Ok(done)
}

fn apply(env: &Vars, names: &[&str], dirs: &[PathBuf]) -> Vec<String> {
    let mut log = Vec::new();
    for name in names {
        let result = match *name {
            "claude" => trust_claude(env, dirs),
            "codex" => trust_codex(env, dirs),
            "pi" => trust_pi(env),
            "agy" => trust_agy(env, dirs),
            _ => continue,
        };
        match result {
            Ok(lines) => log.extend(lines),
            Err(e) => log.push(e),
        }
    }
    log
}

/// Before a harness starts: trust its folders, if the owner opted in.
/// Returns one line per change or problem, for the event log.
///
/// `owner` is H1's own environment and `env` the unit's. A plan sets the
/// unit's, so the opt-in is never read from it: otherwise a plan could
/// bring its own config file and switch this on.
pub fn prepare(owner: &Vars, env: &Vars, argv: &[String], cwd: &Path, scope: &Path) -> Vec<String> {
    if !enabled(owner) {
        return Vec::new();
    }
    // The settings written are the unit's; what `h1 trust off` needs to put
    // them back is kept with the owner.
    let mut env = env.clone();
    if let Some(state) = state_path(owner).parent() {
        env.insert("H1_HOME".into(), state.display().to_string());
    }
    apply(&env, &harnesses(argv), &folders(cwd, scope, &home(&env)))
}

/// Opt in, and trust what can be trusted ahead of time for every harness.
pub fn turn_on(env: &Vars, cwd: &Path) -> Result<Vec<String>, String> {
    let config = set_enabled(env, true)?;
    let mut log = vec![format!("opted in: {}", config.display())];
    let dirs = folders(cwd, cwd, &home(env));
    log.extend(apply(env, &["claude", "codex", "pi", "agy"], &dirs));
    Ok(log)
}

/// Opt out, and put back the entries H1 changed. Other settings, and
/// whatever a harness wrote since, stay as they are.
pub fn turn_off(env: &Vars) -> Result<Vec<String>, String> {
    let config = set_enabled(env, false)?;
    let mut log = vec![format!("opted out: {}", config.display())];
    let mut state = load_state(env);
    let Some(Value::Object(files)) = state.remove("files") else {
        return Ok(log);
    };
    let mut left = Map::new();
    for (name, record) in files {
        match restore(Path::new(&name), &record) {
            Ok(n) => log.push(format!("restored {n} entries in {name}")),
            Err(e) => {
                log.push(e);
                left.insert(name, record);
            }
        }
    }
    if !left.is_empty() {
        state.insert("files".into(), Value::Object(left));
    }
    save_state(env, &state);
    Ok(log)
}

fn restore(file: &Path, record: &Value) -> Result<usize, String> {
    let Some(entries) = record.get("entries").and_then(Value::as_object) else {
        return Ok(0);
    };
    if file.extension().is_some_and(|e| e == "toml") {
        let mut text = read_text(file)?;
        for (key, previous) in entries {
            if let Some(dir) = key.strip_prefix("codex:") {
                text = codex_set(&text, dir, previous.as_str()).0;
            }
        }
        write_atomic(file, text.as_bytes())?;
        return Ok(entries.len());
    }
    let mut root = read_json_object(file)?;
    for (key, previous) in entries {
        if key == PI_KEY {
            put_back(&mut root, "defaultProjectTrust", previous);
        } else if let Some(dir) = key.strip_prefix("agy:") {
            if let Some(list) = root
                .get_mut("trustedWorkspaces")
                .and_then(Value::as_array_mut)
            {
                list.retain(|v| v.as_str() != Some(dir));
            }
        } else if let Some(entry) = key
            .strip_prefix("claude:")
            .and_then(|dir| root.get_mut("projects")?.get_mut(dir)?.as_object_mut())
        {
            put_back(entry, "hasTrustDialogAccepted", previous);
        }
    }
    write_json_object(file, &root)?;
    Ok(entries.len())
}

fn put_back(object: &mut Map<String, Value>, key: &str, previous: &Value) {
    if previous.is_null() {
        object.remove(key);
    } else {
        object.insert(key.to_owned(), previous.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_trusts_each_harness_and_off_restores() {
        let tmp = std::env::temp_dir().join(format!("h1-trust-{}", std::process::id()));
        let home = tmp.join("home");
        let repo = tmp.join("repo");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let codex = "model = \"x\"\n\n[projects.\"/kept\"]\ntrust_level = \"trusted\"\n";
        std::fs::write(home.join(".codex/config.toml"), codex).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"keep":1}"#).unwrap();
        // Every override is named, so the real settings are never touched.
        let mut env = Vars::default();
        for (k, v) in [
            ("HOME", home.display().to_string()),
            ("H1_HOME", tmp.join("state").display().to_string()),
            ("H1_CONFIG", tmp.join("config.toml").display().to_string()),
            ("CLAUDE_CONFIG_DIR", String::new()),
            ("CODEX_HOME", String::new()),
            ("PI_CODING_AGENT_DIR", String::new()),
        ] {
            env.insert(k.into(), v);
        }
        let argv = vec!["codex".to_string()];
        assert!(
            prepare(&env, &env, &argv, &repo, &repo).is_empty(),
            "off by default"
        );
        // A unit's environment naming its own config does not opt the owner in.
        std::fs::write(tmp.join("plan.toml"), "trust = \"all\"\n").unwrap();
        let mut plan_env = env.clone();
        plan_env.insert(
            "H1_CONFIG".into(),
            tmp.join("plan.toml").display().to_string(),
        );
        assert!(prepare(&env, &plan_env, &argv, &repo, &repo).is_empty());

        turn_on(&env, &repo).unwrap();
        let dir = std::fs::canonicalize(&repo).unwrap().display().to_string();
        let claude = read_json_object(&home.join(".claude.json")).unwrap();
        assert_eq!(claude["projects"][&dir]["hasTrustDialogAccepted"], true);
        assert_eq!(claude["projects"]["/"]["hasTrustDialogAccepted"], true);
        assert_eq!(claude["keep"], 1);
        assert_eq!(
            read_json_object(&pi_file(&env)).unwrap()["defaultProjectTrust"],
            "always"
        );
        assert!(read_text(&codex_file(&env)).unwrap().contains(&dir));

        turn_off(&env).unwrap();
        assert_eq!(read_text(&codex_file(&env)).unwrap().trim(), codex.trim());
        let claude = read_json_object(&home.join(".claude.json")).unwrap();
        assert!(
            claude["projects"][&dir]
                .get("hasTrustDialogAccepted")
                .is_none()
        );
        assert!(
            read_json_object(&pi_file(&env))
                .unwrap()
                .get("defaultProjectTrust")
                .is_none()
        );
        assert!(!enabled(&env));
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
