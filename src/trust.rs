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
                if part.as_os_str() == "worktrees"
                    && i >= 2
                    && parts[i - 1].as_os_str() == ".git"
                {
                    return Some(parts[..i - 1].iter().collect());
                }
            }
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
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
    let base = crate::scope::home_in(env)
        .unwrap_or_else(|| home(env).join(".local/state/h1"));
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
    let entry = files
        .entry(file.display().to_string())
        .or_insert_with(|| {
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
// PART2
