//! A unit sees only its house's sign-in: a private copy holding just the
//! one provider's API key, never the user's whole sign-in folder. OAuth
//! sign-ins cannot be copied (the copy would sign the user out), so those
//! houses keep sharing the user's own.

use crate::env::Vars;
use serde_json::{Map, Value, json};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Private,
    /// Keeps the user's sign-in, for this reason.
    Own(&'static str),
}

pub struct Made {
    pub env: Vec<(String, String)>,
    /// Every copied key value, so screens and logs can mask them.
    pub keys: Vec<String>,
    pub kind: Kind,
}

const OAUTH: &str = "an OAuth sign-in cannot be copied without signing you out";

fn program(argv: &[String]) -> &str {
    argv.first()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("")
}

/// `--flag value` and `--flag=value` both arrive.
fn flag(argv: &[String], name: &str) -> Option<String> {
    let mut it = argv.iter().skip(1);
    while let Some(arg) = it.next() {
        if arg == name {
            return it.next().cloned();
        }
        if let Some(value) = arg.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Some(value.to_owned());
        }
    }
    None
}

fn has_flag(argv: &[String], name: &str) -> bool {
    argv.iter()
        .skip(1)
        .any(|a| a == name || a.starts_with(&format!("{name}=")))
}

fn source_dir(env: &Vars, var: &str, home_tail: &str) -> Option<PathBuf> {
    if let Some(dir) = env.get(var).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    env.get("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| Path::new(home).join(home_tail))
}

/// The JSON object in `path`, or None when there is no such file.
fn read_json(path: &Path) -> Result<Option<Map<String, Value>>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        _ => Err(format!("{} is not a JSON object", path.display())),
    }
}

fn pi_provider(argv: &[String]) -> Option<String> {
    if let Some(provider) = flag(argv, "--provider").filter(|v| !v.is_empty()) {
        return Some(provider);
    }
    let model = flag(argv, "--model")?;
    let (provider, _) = model.split_once('/')?;
    (!provider.is_empty()).then(|| provider.to_owned())
}

/// Why pi must share, if it must. A file that is not JSON is Private here;
/// `make` reports it as an error instead of silently sharing.
fn pi_own(argv: &[String], env: &Vars) -> Option<&'static str> {
    let Some(provider) = pi_provider(argv) else {
        return Some("no --provider on the command");
    };
    let Some(dir) = source_dir(env, "PI_CODING_AGENT_DIR", ".pi/agent") else {
        return Some("no HOME to find the pi sign-in in");
    };
    let Ok(Some(auth)) = read_json(&dir.join("auth.json")) else {
        return None;
    };
    match auth.get(&provider) {
        None => None,
        Some(entry) if entry.get("type").and_then(Value::as_str) == Some("api_key") => None,
        Some(entry) if entry.get("type").and_then(Value::as_str) == Some("oauth") => Some(OAUTH),
        Some(_) => Some("a sign-in that is not an API key cannot be copied"),
    }
}

fn codex_own(env: &Vars) -> Option<&'static str> {
    let Some(dir) = source_dir(env, "CODEX_HOME", ".codex") else {
        return env_key(env, &["OPENAI_API_KEY", "CODEX_API_KEY"])
            .is_none()
            .then_some("no HOME to find the codex sign-in in");
    };
    match read_json(&dir.join("auth.json")) {
        Ok(Some(auth))
            if auth
                .get("OPENAI_API_KEY")
                .and_then(Value::as_str)
                .is_some_and(|k| !k.is_empty()) =>
        {
            None
        }
        Ok(_) if env_key(env, &["OPENAI_API_KEY", "CODEX_API_KEY"]).is_some() => None,
        Ok(Some(_)) => Some(OAUTH),
        Ok(None) => Some("no codex sign-in file"),
        Err(_) => None,
    }
}

fn env_key<'a>(env: &'a Vars, names: &[&str]) -> Option<&'a String> {
    names
        .iter()
        .filter_map(|name| env.get(*name))
        .find(|v| !v.is_empty())
}

/// What `make` would do, reading files and writing nothing.
pub fn plan(argv: &[String], env: &Vars) -> Kind {
    let own = match program(argv) {
        "pi" => pi_own(argv, env),
        "codex" => codex_own(env),
        "claude" => env_key(env, &["ANTHROPIC_API_KEY"])
            .is_none()
            .then_some(OAUTH),
        _ => Some("H1 does not know this program's sign-in files"),
    };
    own.map_or(Kind::Private, Kind::Own)
}

fn mkdir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Key values inside a copied entry, by field name.
fn collect_keys(value: &Value, keys: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (name, inner) in map {
                if matches!(name.as_str(), "key" | "apiKey" | "api_key")
                    && let Some(key) = inner.as_str().filter(|k| !k.is_empty())
                {
                    keys.push(key.to_owned());
                }
                collect_keys(inner, keys);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_keys(item, keys)),
        _ => {}
    }
}

fn own(reason: &'static str) -> Made {
    Made {
        env: Vec::new(),
        keys: Vec::new(),
        kind: Kind::Own(reason),
    }
}

/// Build the private sign-in folder, or decide the house keeps the user's.
pub fn make(argv: &[String], env: &Vars, private: &Path, session: &Path) -> Result<Made, String> {
    match plan(argv, env) {
        Kind::Own(reason) => return Ok(own(reason)),
        Kind::Private => {}
    }
    if let Some(parent) = private.parent().filter(|p| !p.as_os_str().is_empty()) {
        mkdir(parent)?;
    }
    mkdir(private)?;
    match program(argv) {
        "pi" => make_pi(argv, env, private, session),
        "codex" => make_codex(env, private, session),
        "claude" => {
            let dir = private.join("claude");
            mkdir(&dir)?;
            Ok(Made {
                env: vec![("CLAUDE_CONFIG_DIR".into(), dir.display().to_string())],
                keys: env_key(env, &["ANTHROPIC_API_KEY"])
                    .cloned()
                    .into_iter()
                    .collect(),
                kind: Kind::Private,
            })
        }
        _ => Ok(own("H1 does not know this program's sign-in files")),
    }
}

fn make_pi(argv: &[String], env: &Vars, private: &Path, session: &Path) -> Result<Made, String> {
    let provider = pi_provider(argv).expect("plan said private");
    let source = source_dir(env, "PI_CODING_AGENT_DIR", ".pi/agent").expect("plan said private");
    let auth = read_json(&source.join("auth.json"))?.unwrap_or_default();
    let models = read_json(&source.join("models.json"))?.unwrap_or_default();
    let mut keys = Vec::new();
    let mut auth_out = Map::new();
    if let Some(entry) = auth.get(&provider) {
        collect_keys(entry, &mut keys);
        auth_out.insert(provider.clone(), entry.clone());
    }
    let mut providers_out = Map::new();
    if let Some(entry) = models
        .get("providers")
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(&provider))
    {
        collect_keys(entry, &mut keys);
        providers_out.insert(provider, entry.clone());
    }
    let dir = private.join("pi");
    mkdir(&dir)?;
    write_private(&dir.join("auth.json"), &Value::Object(auth_out).to_string())?;
    write_private(
        &dir.join("models.json"),
        &json!({ "providers": providers_out }).to_string(),
    )?;
    write_private(&dir.join("settings.json"), "{}")?;
    let mut out = vec![("PI_CODING_AGENT_DIR".into(), dir.display().to_string())];
    if !has_flag(argv, "--session-dir") {
        mkdir(session)?;
        out.push((
            "PI_CODING_AGENT_SESSION_DIR".into(),
            session.display().to_string(),
        ));
    }
    Ok(Made {
        env: out,
        keys,
        kind: Kind::Private,
    })
}

fn make_codex(env: &Vars, private: &Path, session: &Path) -> Result<Made, String> {
    let auth = match source_dir(env, "CODEX_HOME", ".codex") {
        Some(source) => read_json(&source.join("auth.json"))?.unwrap_or_default(),
        None => Map::new(),
    };
    let dir = private.join("codex");
    mkdir(&dir)?;
    let mut keys = Vec::new();
    if let Some(key) = auth
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
    {
        keys.push(key.to_owned());
        write_private(
            &dir.join("auth.json"),
            &json!({ "OPENAI_API_KEY": key }).to_string(),
        )?;
    } else if let Some(key) = env_key(env, &["OPENAI_API_KEY", "CODEX_API_KEY"]) {
        keys.push(key.clone());
    }
    mkdir(session)?;
    std::os::unix::fs::symlink(session, dir.join("sessions"))
        .map_err(|e| format!("{}: {e}", dir.join("sessions").display()))?;
    Ok(Made {
        env: vec![("CODEX_HOME".into(), dir.display().to_string())],
        keys,
        kind: Kind::Private,
    })
}
