//! Layer 1: the environment of one scope. Every variable with where it came
//! from, the CLI tooling on this host, and the anchor accounts.

use crate::bp::{self, Block};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub type Vars = BTreeMap<String, String>;

/// Tools every scope takes inventory of, declared or not.
const KNOWN_TOOLS: &[&str] = &[
    "act",
    "anchor",
    "aws",
    "bourbon",
    "bun",
    "cargo",
    "clang",
    "cmake",
    "codex",
    "curl",
    "deno",
    "docker",
    "gcc",
    "gh",
    "git",
    "go",
    "jq",
    "kubectl",
    "make",
    "mise",
    "muse",
    "node",
    "npm",
    "nvim",
    "opencode",
    "pi",
    "pnpm",
    "podman",
    "python3",
    "rg",
    "rustc",
    "ssh",
    "tailscale",
    "terraform",
    "tmux",
    "uv",
    "zig",
];

/// Variables of a parent agent or terminal that must not reach a unit.
pub fn is_leak(name: &str) -> bool {
    name.starts_with("CLAUDE")
        || matches!(
            name,
            "AI_AGENT"
                | "H1_UNIT"
                | "H1_PRODUCTION"
                | "H1_UNIT_DIR"
                | "H1_UNIT_URL"
                | "H1_UNIT_TOKEN"
                | "TERM_PROGRAM"
                | "TMUX"
        )
}

pub fn is_secret(name: &str, value: &str) -> bool {
    // A colour is no secret, whatever its name: GUM_LOG_KEY_FOREGROUND=#0d0807.
    if matches!(value.len(), 4..=9)
        && value
            .strip_prefix('#')
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    // Where a shell is, and where an agent socket is, are not secrets.
    let place = matches!(upper.as_str(), "PWD" | "OLDPWD") || upper.ends_with("_SOCK");
    let named = !place
        && ([
            "KEY",
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "PASSWD",
            "CREDENTIAL",
            "COOKIE",
            "DSN",
        ]
        .iter()
        .any(|w| upper.contains(w))
            || upper
                .split('_')
                .any(|w| matches!(w, "PAT" | "PWD" | "PASS" | "AUTH")));
    // A URL with a login in it. `ssh://git@host` names no secret.
    let in_url = value
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .is_some_and(|(auth, _)| !auth.is_empty() && auth != "git" && !auth.contains('/'));
    // Token formats that say what they are.
    let shaped = [
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "sk-",
        "xoxb-",
        "xoxp-",
        "AKIA",
    ]
    .iter()
    .any(|p| value.starts_with(p) && value.len() >= 16)
        || (value.contains("-----BEGIN") && value.contains("PRIVATE KEY"));
    named || in_url || shaped
}

/// What a scope or a plan declares about its environment.
#[derive(Debug, Default, Clone)]
pub struct Spec {
    pub set: Vec<(String, String, String)>,
    pub dotenv: Vec<(PathBuf, String)>,
    pub require: Vec<String>,
    pub tools: Vec<String>,
    pub anchors: Vec<String>,
    pub secret: Vec<String>,
    pub unset: Vec<String>,
    /// Start from the login shell's environment, so every launcher agrees.
    pub login: bool,
}

impl Spec {
    /// Add one `env { }` block. `dir` anchors relative dotenv paths.
    pub fn add(&mut self, block: &Block, dir: &Path, source: &str) -> Result<(), String> {
        for a in &block.attrs {
            let bad = |want: &str| format!("{source} line {}: `{}` must be {want}", a.line, a.key);
            match a.key.as_str() {
                "set" => {
                    for (k, v) in a.value.as_pairs().map_err(bad)? {
                        self.set.push((k, v, source.to_owned()));
                    }
                }
                "dotenv" => {
                    for p in a.value.as_strings().map_err(bad)? {
                        self.dotenv.push((dir.join(p), source.to_owned()));
                    }
                }
                "require" => self.require.extend(a.value.as_strings().map_err(bad)?),
                "tools" => self.tools.extend(a.value.as_strings().map_err(bad)?),
                "anchors" => self.anchors.extend(a.value.as_strings().map_err(bad)?),
                "secret" => self.secret.extend(a.value.as_strings().map_err(bad)?),
                "unset" => self.unset.extend(a.value.as_strings().map_err(bad)?),
                "login" => match a.value.as_str().map_err(bad)? {
                    "yes" => self.login = true,
                    "no" => self.login = false,
                    _ => return Err(bad("\"yes\" or \"no\"")),
                },
                other => {
                    return Err(format!(
                        "{source} line {}: env has no `{other}`; it takes set, dotenv, require, \
                         tools, anchors, secret, unset, login",
                        a.line
                    ));
                }
            }
        }
        Ok(())
    }

    /// The declarations of the scope's own `h1.bp`, if it has one.
    pub fn for_scope(scope: &Path) -> Result<Spec, String> {
        let mut spec = Spec::default();
        let file = scope.join("h1.bp");
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("{}: {e}", file.display())),
        };
        if let Some(text) = text {
            let blocks = bp::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?;
            for block in blocks.iter().filter(|b| b.kind == "env") {
                spec.add(block, scope, "h1.bp")?;
            }
        }
        Ok(spec)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Var {
    pub value: String,
    pub source: String,
    pub secret: bool,
    /// In the secret store: it has no value here, and only a plan that lists
    /// it is given one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Tool {
    pub path: Option<String>,
    pub version: String,
    pub declared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Resolved {
    pub scope: String,
    pub host: String,
    pub os: String,
    pub vars: BTreeMap<String, Var>,
    pub tools: BTreeMap<String, Tool>,
    pub anchors: BTreeMap<String, String>,
    pub problems: Vec<String>,
}

impl Resolved {
    /// What a hosted process gets: real values, without the parent's markers.
    pub fn child_env(&self) -> Vars {
        self.vars
            .iter()
            .filter(|(k, v)| !is_leak(k) && !v.locked)
            .map(|(k, v)| (k.clone(), v.value.clone()))
            .collect()
    }

    /// A copy safe to print: secret values are not kept.
    pub fn masked(&self) -> Resolved {
        let mut out = self.clone();
        for v in out.vars.values_mut().filter(|v| v.secret) {
            v.value = "<secret>".into();
        }
        out
    }

    /// A copy safe to save. Each secret becomes a tag made with this user's
    /// `key`, so `diff` can tell it changed and nobody can read it back.
    pub fn snapshot(&self, key: &[u8]) -> Resolved {
        let mut out = self.clone();
        for (name, v) in out.vars.iter_mut().filter(|(_, v)| v.secret) {
            v.value = format!(
                "<secret {}:{}>",
                tag(key, "key id", ""),
                tag(key, name, &v.value)
            );
        }
        out
    }

    /// Values that must not appear in anything h1 shows.
    pub fn secret_values(&self) -> Vec<String> {
        self.vars
            .values()
            .filter(|v| v.secret && v.value.len() >= 6)
            .map(|v| v.value.clone())
            .collect()
    }
}

fn tag(key: &[u8], name: &str, value: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for part in [key, name.as_bytes(), value.as_bytes()] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct Request<'a> {
    pub scope: &'a Path,
    pub process: &'a Vars,
    pub spec: &'a Spec,
    /// Run the tools and `anchor` to fill in versions and accounts.
    pub probe: bool,
}

pub(crate) fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Read one dotenv file. `known` answers `${NAME}` for names set elsewhere.
/// Problems give line numbers and names, never values.
fn read_dotenv(
    path: &Path,
    known: &Vars,
    problems: &mut Vec<String>,
) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((at, line)) = lines.next() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let here = format!("{} line {}", path.display(), at + 1);
        let Some((name, rest)) = line.strip_prefix("export ").unwrap_or(line).split_once('=')
        else {
            problems.push(format!("{here} is not NAME=value"));
            continue;
        };
        let name = name.trim().to_owned();
        if !is_name(&name) {
            problems.push(format!("{here}: `{name}` is not a variable name"));
            continue;
        }
        let rest = rest.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''));
        let (raw, literal) = match quote {
            Some(q) => {
                // A quoted value may run over several lines.
                let mut body = rest[1..].to_owned();
                let mut value = String::new();
                let after = loop {
                    let mut escaped = false;
                    let mut end = None;
                    for (i, c) in body.char_indices() {
                        if escaped {
                            match c {
                                'n' => value.push('\n'),
                                't' => value.push('\t'),
                                '"' | '\\' | '$' => value.push(c),
                                other => value.extend(['\\', other]),
                            }
                            escaped = false;
                        } else if c == '\\' && q == '"' {
                            escaped = true;
                        } else if c == q {
                            end = Some(i);
                            break;
                        } else {
                            value.push(c);
                        }
                    }
                    if let Some(i) = end {
                        break Some(body[i + 1..].trim().to_owned());
                    }
                    match lines.next() {
                        Some((_, more)) => {
                            value.push('\n');
                            body = more.to_owned();
                        }
                        None => break None,
                    }
                };
                match after {
                    None => {
                        problems.push(format!("{here}: {name} has a quote that never closes"));
                        continue;
                    }
                    Some(t) if !t.is_empty() && !t.starts_with('#') => {
                        problems.push(format!("{here}: {name} has text after its closing quote"));
                        continue;
                    }
                    Some(_) => (value, q == '\''),
                }
            }
            None => {
                let cut = if rest.starts_with('#') {
                    0
                } else {
                    rest.find(" #")
                        .or_else(|| rest.find("\t#"))
                        .unwrap_or(rest.len())
                };
                (rest[..cut].trim_end().to_owned(), false)
            }
        };
        let value = if literal {
            raw
        } else {
            bp::expand(&raw, |wanted| {
                known.get(wanted).cloned().or_else(|| {
                    pairs
                        .iter()
                        .rev()
                        .find(|(k, _)| k == wanted)
                        .map(|(_, v)| v.clone())
                        .or_else(|| {
                            problems.push(format!(
                                "{here}: {name} uses ${{{wanted}}}, which is not set"
                            ));
                            None
                        })
                })
            })
        };
        pairs.push((name, value));
    }
    Ok(pairs)
}

/// What the login shell exports, started from almost nothing.
fn login_env(process: &Vars) -> Result<Vars, String> {
    let (home, shell) = account();
    let pick = |name: &str, or: &str| process.get(name).cloned().unwrap_or_else(|| or.into());
    let shell = pick("SHELL", &shell);
    let mut base = Vars::new();
    base.insert("HOME".into(), pick("HOME", &home));
    base.insert("TERM".into(), "dumb".into());
    for name in ["USER", "LOGNAME", "XDG_RUNTIME_DIR"] {
        if let Some(v) = process.get(name) {
            base.insert(name.into(), v.clone());
        }
    }
    let out = capture(
        Path::new(&shell),
        &["-l", "-c", "env -0"],
        &base,
        Duration::from_secs(10),
    )
    .ok_or_else(|| format!("login shell {shell} did not answer"))?;
    let vars: Vars = out
        .split('\0')
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| is_name(k) && !matches!(*k, "_" | "SHLVL" | "PWD" | "OLDPWD" | "TERM"))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    if vars.contains_key("PATH") {
        Ok(vars)
    } else {
        Err(format!("login shell {shell} exported no PATH"))
    }
}

/// This user's home and shell, for a caller that has neither set.
pub(crate) fn account() -> (String, String) {
    #[cfg(unix)]
    // SAFETY: getpwuid returns a pointer to static storage or null; the
    // strings are copied out at once.
    unsafe {
        let p = libc::getpwuid(libc::getuid());
        if !p.is_null() {
            let text =
                |s: *const libc::c_char| std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned();
            return (text((*p).pw_dir), text((*p).pw_shell));
        }
    }
    (String::new(), "/bin/sh".into())
}

fn hostname(env: &Vars) -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer is writable for the length given.
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
    }
    env.get("COMPUTERNAME").cloned().unwrap_or_default()
}

/// Find an executable on `PATH`, or check a path as given.
pub fn which(name: &str, path: &str) -> Option<PathBuf> {
    let runnable = |p: &Path| {
        let Ok(meta) = p.metadata() else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            meta.is_file()
        }
    };
    if name.contains('/') || name.contains('\\') {
        return Some(PathBuf::from(name)).filter(|p| runnable(p));
    }
    std::env::split_paths(path)
        .flat_map(|dir| {
            let plain = dir.join(name);
            let exe = dir.join(format!("{name}.exe"));
            [plain, exe]
        })
        .find(|p| runnable(p))
}

/// Every command on `path`, each where a shell would find it first.
pub fn commands(path: &str) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    for dir in std::env::split_paths(path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !found.contains_key(&name) && which(&entry.path().to_string_lossy(), "").is_some() {
                found.insert(name, entry.path());
            }
        }
    }
    found
}

/// A command and the one line its manual says about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub name: String,
    pub path: PathBuf,
    pub about: String,
}

/// The commands whose name, or manual line, contains `word`: the exact name
/// first, then names, then what only the manual tells.
pub fn search(word: &str, env: &Vars) -> Vec<Found> {
    let path = env.get("PATH").map(String::as_str).unwrap_or("");
    let all = commands(path);
    // Lines such as `ffmpeg (1)  - ffmpeg media converter`. No manual, or no
    // index of it, leaves the names.
    let manual: BTreeMap<String, String> = which("apropos", path)
        .and_then(|p| {
            let args = ["-l", "-s", "1,6,8", "--", word];
            capture(&p, &args, env, Duration::from_secs(5))
        })
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(" (")?;
            let (_, about) = rest.split_once(" - ")?;
            Some((name.to_owned(), about.trim().to_owned()))
        })
        .collect();
    let wanted = word.to_lowercase();
    let mut out: Vec<(u8, Found)> = all
        .into_iter()
        .filter_map(|(name, path)| {
            let about = manual.get(&name);
            let rank = if name == word {
                0
            } else if name.to_lowercase().contains(&wanted) {
                1
            } else if about.is_some() {
                2
            } else {
                return None;
            };
            let about = about.cloned().unwrap_or_default();
            Some((rank, Found { name, path, about }))
        })
        .collect();
    out.sort_by_key(|(rank, _)| *rank);
    out.into_iter().map(|(_, found)| found).collect()
}

/// A version a scope asks of a tool: `zig@0.15` or `cargo>=1.92`.
pub enum Rule {
    Prefix(Vec<u64>),
    AtLeast(Vec<u64>),
}

impl Rule {
    fn is_empty(&self) -> bool {
        matches!(self, Rule::Prefix(v) | Rule::AtLeast(v) if v.is_empty())
    }

    fn allows(&self, have: &[u64]) -> bool {
        match self {
            Rule::Prefix(want) => have.starts_with(want),
            Rule::AtLeast(want) => have >= want.as_slice(),
        }
    }
}

fn numbers(text: &str) -> Vec<u64> {
    text.split('.')
        .map_while(|p| {
            let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .collect()
}

/// Version lines already read, so an unchanged program is not started again.
#[derive(Default)]
struct Seen {
    old: BTreeMap<String, Known>,
    new: std::sync::Mutex<BTreeMap<String, Known>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Known {
    /// Size and both change times of the file that ran.
    stamp: String,
    at: u64,
    line: String,
}

impl Seen {
    fn file() -> PathBuf {
        crate::scope::home().join("versions.json")
    }

    fn load() -> Seen {
        let old = std::fs::read(Self::file())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Seen {
            old,
            ..Seen::default()
        }
    }

    /// The cached line while the file is the same, else what `run` says. A
    /// version switcher picks by folder or config, so it is asked every time.
    /// A script may start something else, so it is trusted for an hour only.
    fn version(&self, tool: &Path, run: impl FnOnce() -> String) -> String {
        let Some((key, stamp, ttl)) = Self::stamp(tool) else {
            return run();
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if let Some(known) = self.old.get(&key)
            && known.stamp == stamp
            && now.saturating_sub(known.at) < ttl
        {
            return known.line.clone();
        }
        let line = run();
        if !line.is_empty()
            && let Ok(mut new) = self.new.lock()
        {
            let known = Known {
                stamp,
                at: now,
                line: line.clone(),
            };
            new.insert(key, known);
        }
        line
    }

    fn stamp(tool: &Path) -> Option<(String, String, u64)> {
        let real = std::fs::canonicalize(tool).ok()?;
        let switcher = matches!(
            real.file_name()?.to_str()?,
            "mise" | "rustup" | "asdf" | "volta-shim"
        );
        if switcher || tool.components().any(|c| c.as_os_str() == "shims") {
            return None;
        }
        let meta = std::fs::metadata(&real).ok()?;
        let nanos = |t: std::io::Result<std::time::SystemTime>| {
            t.ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos())
        };
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt as _;
            format!("{}.{}", meta.ctime(), meta.ctime_nsec())
        };
        #[cfg(not(unix))]
        let changed = String::new();
        let mut start = [0u8; 2];
        let script = std::fs::File::open(&real)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut start))
            .is_ok()
            && &start == b"#!";
        Some((
            // The name run matters: one file can answer to many names.
            format!("{}\n{}", tool.display(), real.display()),
            format!("{} {} {changed}", meta.len(), nanos(meta.modified())),
            if script { 3600 } else { 7 * 86_400 },
        ))
    }

    fn save(self) {
        let Ok(new) = self.new.into_inner() else {
            return;
        };
        if new.is_empty() {
            return;
        }
        let mut all = self.old;
        all.extend(new);
        let file = Self::file();
        let temp = file.with_extension(format!("{}.tmp", std::process::id()));
        // A cache: failing to keep it only costs the next run some time.
        if let Some(dir) = file.parent()
            && std::fs::create_dir_all(dir).is_ok()
            && let Ok(bytes) = serde_json::to_vec(&all)
            && std::fs::write(&temp, bytes).is_ok()
        {
            let _ = std::fs::rename(&temp, &file);
        }
    }
}

/// The first version-like word of a `--version` line.
pub fn version(line: &str) -> Option<Vec<u64>> {
    line.split_whitespace()
        .map(|w| w.trim_start_matches("go").trim_start_matches('v'))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
        .map(numbers)
}

/// The tool's name and the version rule, if the declaration has one.
pub fn wanted(spec: &str) -> (&str, Option<Rule>) {
    if let Some((name, v)) = spec.split_once(">=") {
        (name.trim(), Some(Rule::AtLeast(numbers(v.trim()))))
    } else if let Some((name, v)) = spec.split_once('@') {
        (name.trim(), Some(Rule::Prefix(numbers(v.trim()))))
    } else {
        (spec, None)
    }
}

/// Run a short command and return its output, or nothing if it is slow.
pub(crate) fn capture(
    program: &Path,
    args: &[&str],
    env: &Vars,
    limit: Duration,
) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let end = Instant::now() + limit;
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    reader.join().ok()
}

fn anchor_accounts(env: &Vars) -> BTreeMap<String, String> {
    let path = env.get("PATH").map(String::as_str).unwrap_or("");
    let listing = which("anchor", path)
        .and_then(|p| capture(&p, &["ls"], env, Duration::from_secs(10)))
        .unwrap_or_default();
    listing
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut f = line.split_whitespace().skip(1);
            let account = f.next()?;
            let status = match f.next()? {
                "yes" => f.next()?,
                other => other,
            };
            Some((account.to_owned(), status.to_owned()))
        })
        .collect()
}

pub fn resolve(req: Request) -> Resolved {
    resolve_keeping(req, true)
}

/// `resolve` for a command that changes nothing: tool versions already kept
/// are used, and none are added.
pub(crate) fn look(req: Request) -> Resolved {
    resolve_keeping(req, false)
}

fn resolve_keeping(req: Request, keep: bool) -> Resolved {
    let spec = req.spec;
    let mut problems = Vec::new();
    let mut vars: BTreeMap<String, Var> = BTreeMap::new();
    let put = |vars: &mut BTreeMap<String, Var>, k: String, value: String, source: String| {
        let secret = spec.secret.contains(&k) || is_secret(&k, &value);
        vars.insert(
            k,
            Var {
                value,
                source,
                secret,
                locked: false,
            },
        );
    };

    let login = match spec.login.then(|| login_env(req.process)) {
        Some(Ok(vars)) => vars,
        Some(Err(e)) => {
            problems.push(e);
            Vars::new()
        }
        None => Vars::new(),
    };
    let mut process = login.clone();
    process.extend(req.process.clone());
    // The login PATH comes first, so tools resolve the same from anywhere;
    // whatever else the caller had follows.
    if let Some(base) = login.get("PATH") {
        let mut dirs: Vec<&str> = base.split(':').collect();
        for extra in req
            .process
            .get("PATH")
            .map_or("", String::as_str)
            .split(':')
        {
            if !extra.is_empty() && !dirs.contains(&extra) {
                dirs.push(extra);
            }
        }
        process.insert("PATH".into(), dirs.join(":"));
    }

    // Lowest first: dotenv files, then the calling process, then `set`.
    for (file, from) in &spec.dotenv {
        match read_dotenv(file, &process, &mut problems) {
            Ok(pairs) => {
                for (k, v) in pairs {
                    put(&mut vars, k, v, format!("dotenv {}", file.display()));
                }
            }
            Err(e) => problems.push(format!("{from}: dotenv {e}")),
        }
    }
    for (k, v) in &process {
        let from = if req.process.contains_key(k) {
            "process"
        } else {
            "login"
        };
        put(&mut vars, k.clone(), v.clone(), from.into());
    }
    // The store's names, not its values. What is already set wins.
    if let Some(home) = crate::scope::home_in(req.process) {
        for name in crate::secrets::Store::at(&home).names() {
            vars.entry(name).or_insert_with(|| Var {
                value: String::new(),
                source: "store".into(),
                secret: true,
                locked: true,
            });
        }
    }
    let scope_text = req.scope.display().to_string();
    for (k, v, from) in &spec.set {
        if !is_name(k) {
            problems.push(format!("{from}: `{k}` is not a variable name"));
            continue;
        }
        let mut uses_secret = false;
        let value = bp::expand(v, |name| {
            if name == "scope" {
                return Some(scope_text.clone());
            }
            let found = name.strip_prefix("env.").and_then(|n| vars.get(n));
            match found {
                Some(var) if var.locked => {
                    problems.push(format!(
                        "{from}: {k} uses ${{{name}}}, which is in the secret store; \
                         only a plan's `secrets` hands it out"
                    ));
                    None
                }
                Some(var) => {
                    uses_secret |= var.secret;
                    Some(var.value.clone())
                }
                None => {
                    problems.push(format!("{from}: {k} uses ${{{name}}}, which is not set"));
                    None
                }
            }
        });
        put(&mut vars, k.clone(), value, from.clone());
        if uses_secret && let Some(var) = vars.get_mut(k) {
            var.secret = true;
        }
    }
    put(
        &mut vars,
        "H1_SCOPE".into(),
        scope_text.clone(),
        "h1".into(),
    );
    for name in &spec.unset {
        vars.remove(name);
    }

    for name in &spec.require {
        if vars
            .get(name)
            .is_none_or(|v| v.value.is_empty() && !v.locked)
        {
            problems.push(format!("required variable {name} is not set"));
        }
    }

    let env: Vars = vars
        .iter()
        .filter(|(_, v)| !v.locked)
        .map(|(k, v)| (k.clone(), v.value.clone()))
        .collect();
    let path = env.get("PATH").cloned().unwrap_or_default();
    let mut names: Vec<&str> = KNOWN_TOOLS.to_vec();
    names.extend(spec.tools.iter().map(|t| wanted(t).0));
    names.sort_unstable();
    names.dedup();
    let seen = if req.probe {
        Seen::load()
    } else {
        Seen::default()
    };
    let tools: BTreeMap<String, Tool> = std::thread::scope(|s| {
        let jobs: Vec<_> = names
            .iter()
            .map(|&name| {
                let (env, path, seen) = (&env, &path, &seen);
                let declared = spec.tools.iter().any(|t| wanted(t).0 == name);
                s.spawn(move || {
                    let found = which(name, path);
                    let version = match &found {
                        Some(p) if req.probe => {
                            let flags: &[&str] = match name {
                                "go" | "zig" => &["version"],
                                "kubectl" => &["version", "--client"],
                                "tmux" => &["-V"],
                                _ => &["--version"],
                            };
                            seen.version(p, || {
                                capture(p, flags, env, Duration::from_secs(8))
                                    .and_then(|o| o.lines().next().map(|l| l.trim().to_owned()))
                                    .unwrap_or_default()
                            })
                        }
                        _ => String::new(),
                    };
                    let tool = Tool {
                        path: found.map(|p| p.display().to_string()),
                        version,
                        declared,
                    };
                    (name.to_owned(), tool)
                })
            })
            .collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    if keep {
        seen.save();
    }
    for (name, tool) in &tools {
        if tool.declared && tool.path.is_none() {
            problems.push(format!("tool {name} is not on PATH"));
        }
    }

    for spec_tool in spec.tools.iter().filter(|_| req.probe) {
        let (name, Some(rule)) = wanted(spec_tool) else {
            continue;
        };
        if rule.is_empty() {
            problems.push(format!("tool rule `{spec_tool}` has no version number"));
            continue;
        }
        let Some(tool) = tools.get(name).filter(|t| t.path.is_some()) else {
            continue;
        };
        match version(&tool.version) {
            Some(have) if rule.allows(&have) => {}
            _ => problems.push(format!(
                "tool {name} is \"{}\", the scope wants {spec_tool}",
                tool.version
            )),
        }
    }

    let anchors = if req.probe {
        anchor_accounts(&env)
    } else {
        BTreeMap::new()
    };
    if req.probe {
        for want in &spec.anchors {
            match anchors.get(want).map(String::as_str) {
                Some("ok" | "warn") => {}
                Some(status) => problems.push(format!("anchor {want} is {status}")),
                None => problems.push(format!("anchor {want} is not logged in (anchor login)")),
            }
        }
    }

    let host = hostname(&env);
    Resolved {
        scope: scope_text,
        host,
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        vars,
        tools,
        anchors,
        problems,
    }
}

/// What differs from `old` to `new`, one line each.
pub fn diff(old: &Resolved, new: &Resolved) -> Vec<String> {
    fn walk<T: PartialEq>(
        out: &mut Vec<String>,
        what: &str,
        old: &BTreeMap<String, T>,
        new: &BTreeMap<String, T>,
        show: impl Fn(&T) -> String,
    ) {
        let mut keys: Vec<&String> = old.keys().chain(new.keys()).collect();
        keys.sort_unstable();
        keys.dedup();
        for k in keys {
            match (old.get(k), new.get(k)) {
                (Some(a), None) => out.push(format!("- {what} {k} = {}", show(a))),
                (None, Some(b)) => out.push(format!("+ {what} {k} = {}", show(b))),
                (Some(a), Some(b)) if show(a) != show(b) => {
                    out.push(format!("~ {what} {k}: {} -> {}", show(a), show(b)));
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    for (what, a, b) in [
        ("scope", &old.scope, &new.scope),
        ("host", &old.host, &new.host),
        ("os", &old.os, &new.os),
    ] {
        if a != b {
            out.push(format!("~ {what}: {a} -> {b}"));
        }
    }
    let names: std::collections::BTreeSet<&String> =
        old.vars.keys().chain(new.vars.keys()).collect();
    let show = |v: &Var| {
        if v.secret {
            "<secret>".to_owned()
        } else {
            v.value.clone()
        }
    };
    // Tags made with different keys cannot be compared.
    let key_of = |v: &str| {
        v.strip_prefix("<secret ")
            .and_then(|t| t.split_once(':'))
            .map(|(k, _)| k.to_owned())
    };
    for k in names {
        match (old.vars.get(k), new.vars.get(k)) {
            (Some(a), None) => out.push(format!("- var {k} = {}", show(a))),
            (None, Some(b)) => out.push(format!("+ var {k} = {}", show(b))),
            (Some(a), Some(b)) if a.value != b.value => {
                if key_of(&a.value) != key_of(&b.value) && (a.secret || b.secret) {
                    out.push(format!(
                        "? var {k}: secret, not comparable between these two"
                    ));
                } else {
                    out.push(format!("~ var {k}: {} -> {}", show(a), show(b)));
                }
            }
            _ => {}
        }
    }
    walk(&mut out, "tool", &old.tools, &new.tools, |t| {
        match &t.path {
            Some(p) => format!("{p} {}", t.version),
            None => "missing".into(),
        }
    });
    walk(&mut out, "anchor", &old.anchors, &new.anchors, Clone::clone);
    out
}
