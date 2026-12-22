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
    "act", "anchor", "bourbon", "cargo", "codex", "docker", "gh", "git", "muse", "node",
    "opencode", "pi", "podman", "python3", "rustc", "zig",
];

/// Variables of a parent agent or terminal that must not reach a unit.
pub fn is_leak(name: &str) -> bool {
    name.starts_with("CLAUDE")
        || matches!(
            name,
            "AI_AGENT" | "H1_UNIT" | "H1_PRODUCTION" | "H1_UNIT_DIR" | "TERM_PROGRAM" | "TMUX"
        )
}

pub fn is_secret(name: &str, value: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let named = [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "COOKIE",
    ]
    .iter()
    .any(|w| upper.contains(w));
    // A URL that carries a password.
    let in_url = value
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .is_some_and(|(auth, _)| auth.contains(':') && !auth.contains('/'));
    named || in_url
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
                other => {
                    return Err(format!(
                        "{source} line {}: env has no `{other}`; it takes set, dotenv, require, \
                         tools, anchors, secret, unset",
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
        if let Ok(text) = std::fs::read_to_string(&file) {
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
            .filter(|(k, _)| !is_leak(k))
            .map(|(k, v)| (k.clone(), v.value.clone()))
            .collect()
    }

    /// A copy safe to print or save: secret values are not kept.
    pub fn masked(&self) -> Resolved {
        let mut out = self.clone();
        for v in out.vars.values_mut().filter(|v| v.secret) {
            v.value = "<secret>".into();
        }
        out
    }
}

pub struct Request<'a> {
    pub scope: &'a Path,
    pub process: &'a Vars,
    pub spec: &'a Spec,
    /// Run the tools and `anchor` to fill in versions and accounts.
    pub probe: bool,
}

fn read_dotenv(path: &Path) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("export ").unwrap_or(l).split_once('='))
        .map(|(k, v)| {
            let v = v.trim();
            let v = ['"', '\'']
                .iter()
                .find_map(|&q| v.strip_prefix(q)?.strip_suffix(q))
                .unwrap_or(v);
            (k.trim().to_owned(), v.to_owned())
        })
        .collect())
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

/// A version a scope asks of a tool: `zig@0.15` or `cargo>=1.92`.
pub enum Rule {
    Prefix(Vec<u64>),
    AtLeast(Vec<u64>),
}

impl Rule {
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

/// The first version-like word of a `--version` line.
pub fn version(line: &str) -> Option<Vec<u64>> {
    line.split_whitespace()
        .map(|w| w.trim_start_matches('v'))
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
fn capture(program: &Path, args: &[&str], env: &Vars, limit: Duration) -> Option<String> {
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
    let spec = req.spec;
    let mut problems = Vec::new();
    let mut vars: BTreeMap<String, Var> = BTreeMap::new();
    let mut put = |k: String, value: String, source: String| {
        let secret = spec.secret.contains(&k) || is_secret(&k, &value);
        vars.insert(
            k,
            Var {
                value,
                source,
                secret,
            },
        );
    };

    // Lowest first: dotenv files, then the calling process, then `set`.
    for (file, from) in &spec.dotenv {
        match read_dotenv(file) {
            Ok(pairs) => {
                for (k, v) in pairs {
                    put(k, v, format!("dotenv {}", file.display()));
                }
            }
            Err(e) => problems.push(format!("{from}: dotenv {e}")),
        }
    }
    for (k, v) in req.process {
        put(k.clone(), v.clone(), "process".into());
    }
    let scope_text = req.scope.display().to_string();
    for (k, v, from) in &spec.set {
        let value = bp::expand(v, |name| match name {
            "scope" => Some(scope_text.clone()),
            _ => name
                .strip_prefix("env.")
                .map(|n| req.process.get(n).cloned().unwrap_or_default()),
        });
        put(k.clone(), value, from.clone());
    }
    put("H1_SCOPE".into(), scope_text.clone(), "h1".into());
    for name in &spec.unset {
        vars.remove(name);
    }

    for name in &spec.require {
        if vars.get(name).is_none_or(|v| v.value.is_empty()) {
            problems.push(format!("required variable {name} is not set"));
        }
    }

    let env: Vars = vars
        .iter()
        .map(|(k, v)| (k.clone(), v.value.clone()))
        .collect();
    let path = env.get("PATH").cloned().unwrap_or_default();
    let mut names: Vec<&str> = KNOWN_TOOLS.to_vec();
    names.extend(spec.tools.iter().map(|t| wanted(t).0));
    names.sort_unstable();
    names.dedup();
    let tools: BTreeMap<String, Tool> = std::thread::scope(|s| {
        let jobs: Vec<_> = names
            .iter()
            .map(|&name| {
                let (env, path) = (&env, &path);
                let declared = spec.tools.iter().any(|t| wanted(t).0 == name);
                s.spawn(move || {
                    let found = which(name, path);
                    let version = match &found {
                        Some(p) if req.probe => {
                            let flag = if name == "zig" {
                                "version"
                            } else {
                                "--version"
                            };
                            capture(p, &[flag], env, Duration::from_secs(8))
                                .and_then(|o| o.lines().next().map(|l| l.trim().to_owned()))
                                .unwrap_or_default()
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
    for (name, tool) in &tools {
        if tool.declared && tool.path.is_none() {
            problems.push(format!("tool {name} is not on PATH"));
        }
    }

    for spec_tool in spec.tools.iter().filter(|_| req.probe) {
        let (name, Some(rule)) = wanted(spec_tool) else {
            continue;
        };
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

    let host = std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .or_else(|| env.get("COMPUTERNAME").cloned())
        .unwrap_or_default();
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
    let (old, new) = (old.masked(), new.masked());
    walk(&mut out, "var", &old.vars, &new.vars, |v| v.value.clone());
    walk(&mut out, "tool", &old.tools, &new.tools, |t| {
        match &t.path {
            Some(p) => format!("{p} {}", t.version),
            None => "missing".into(),
        }
    });
    walk(&mut out, "anchor", &old.anchors, &new.anchors, Clone::clone);
    out
}
