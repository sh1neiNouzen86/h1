//! Layer 4: a `.bp` file and the production build made from it. A build either
//! succeeds completely or reports every problem, before anything starts.
//!
//! `production` is the one block for both services (`run`) and agent units
//! (`houses`).

use crate::bp::{self, Attr, Block};
use crate::env::{self, Resolved, Vars};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) const MAX_UNITS: u32 = 200;

fn default_spin() -> u32 {
    8
}

fn default_queue() -> u32 {
    5
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Check {
    /// Healthy once it has stayed up for a moment.
    None,
    Tcp(u16),
    Http(String),
    Cmd(String),
    /// Text that shows up on the terminal.
    Log(String),
    File(PathBuf),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Service {
    pub run: Vec<String>,
    pub health: Check,
    pub restart: u32,
    pub every_ms: u64,
    pub timeout_s: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decide {
    pub house: String,
    pub question: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observer {
    pub house: String,
    pub question: String,
    pub rounds: u32,
    #[serde(default)]
    pub validate: Option<String>,
    #[serde(default)]
    pub spawn_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    /// The ladder: first choice first.
    pub houses: Vec<String>,
    pub units: u32,
    /// At most this many units waiting or running at once.
    #[serde(default = "default_queue")]
    pub queue: u32,
    pub brief: String,
    pub done: Option<Check>,
    pub stall_s: u64,
    /// Same call this many times in the last twice as many: spinning. 0 is off.
    #[serde(default = "default_spin")]
    pub spin: u32,
    /// Calls in a row with no edit or write: drifting. 0 (default) is off.
    #[serde(default)]
    pub drift: u32,
    /// Tokens one unit may use before it is replaced.
    pub budget: Option<u64>,
    pub respawn: u32,
    /// Ask a model in this house whether to spawn one more unit.
    #[serde(default)]
    pub decide: Option<Decide>,
    /// Folder whose `*.md` files are jobs, one unit per file, forever.
    #[serde(default)]
    pub jobs: Option<PathBuf>,
    /// A fresh session judges each finished unit and may send it back.
    #[serde(default)]
    pub review: Option<Decide>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Kind {
    Service(Service),
    Agent(Agent),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Production {
    pub name: String,
    pub after: Vec<String>,
    /// The part (production line) this belongs to; grouping only.
    #[serde(default)]
    pub part: Option<String>,
    pub cwd: PathBuf,
    pub env: Vars,
    #[serde(default)]
    pub mcp: Vec<String>,
    /// Secret variables, by name, that this block's processes get.
    #[serde(default)]
    pub secrets: Vec<String>,
    pub kind: Kind,
}

/// Provider capacity: how one unit is started there, and how many fit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct House {
    pub name: String,
    pub run: Vec<String>,
    /// An ACP agent command instead of `run`: one process, many sessions.
    #[serde(default)]
    pub acp: Vec<String>,
    /// Sessions one ACP process may hold at once.
    #[serde(default)]
    pub sessions: u32,
    /// Tool kinds an ACP unit may use without being asked.
    #[serde(default)]
    pub allow: Vec<String>,
    pub slots: u32,
    pub env: Vars,
    /// Screen text that means the provider, not the unit, is in trouble.
    pub fail: Vec<String>,
    /// Typed into a unit at half its token budget.
    pub compact: Option<String>,
    pub cooldown_s: u64,
    /// Must pass before a unit is sent there.
    pub probe: Option<Check>,
    /// Secret variables, by name, that this block's processes get.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Start agents with nothing of their own loaded.
    #[serde(default)]
    pub bare: bool,
    /// Sandbox its units: always, never, or (unset) where H1 can.
    #[serde(default)]
    pub bunker: Option<bool>,
    /// More folders a sandboxed unit may read.
    #[serde(default)]
    pub read: Vec<String>,
    /// More folders a sandboxed unit may write.
    #[serde(default)]
    pub write: Vec<String>,
}

/// How an MCP server is shared between units. `Auto` is not written in
/// the plan; it is decided when the server answers.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Share {
    Auto,
    Scope,
    Unit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mcp {
    pub name: String,
    pub run: Vec<String>,
    pub env: Vars,
    pub share: Share,
    pub calls: u32,
    pub idle_ms: u64,
    pub deny: Vec<String>,
    /// Secret variables, by name, that this block's processes get.
    #[serde(default)]
    pub secrets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub file: PathBuf,
    pub scope: PathBuf,
    pub env: Vars,
    pub houses: Vec<House>,
    #[serde(default)]
    pub mcps: Vec<Mcp>,
    #[serde(default)]
    pub embedder: Option<crate::recall::Embedder>,
    #[serde(default)]
    pub observer: Option<Observer>,
    /// In build order: everything comes after what it waits for.
    pub productions: Vec<Production>,
    pub spawn_every_ms: u64,
    /// The host's tooling, as every unit is told it.
    pub tools: String,
    /// Secret values, so nothing h1 shows can carry one.
    pub secrets: Vec<String>,
    /// `--var` values, kept so the plan can be built again.
    pub vars: Vars,
    /// What the scope declared, as every unit is told it. No secret values.
    pub briefing: String,
    /// Values of the secrets some block lists. `env` holds no secret.
    #[serde(default)]
    pub granted: Vars,
    /// Secrets set here that no block lists.
    #[serde(default)]
    pub withheld: Vec<String>,
    /// Names some block lists whose values are still in the secret store.
    #[serde(default)]
    pub locked: Vec<String>,
    /// SHA-256 of the plan file's text, so a resume can tell it changed.
    #[serde(default)]
    pub digest: String,
}

impl Plan {
    /// Take the values read from the secret store.
    pub fn unlock(&mut self, values: Vars) {
        self.secrets
            .extend(values.values().filter(|v| v.len() >= 6).cloned());
        self.granted.extend(values);
    }

    /// Unlock from the kept passphrase only, never prompting: for a daemon
    /// resuming a plan with no terminal to ask on.
    pub fn unlock_kept(&mut self) -> Result<(), String> {
        if self.locked.is_empty() {
            return Ok(());
        }
        let values = crate::secrets::Store::at(&crate::scope::home()).open(&self.locked, false)?;
        self.unlock(values);
        Ok(())
    }

    /// `env` plus the secrets these names ask for.
    pub fn env_for<'a>(&self, names: impl IntoIterator<Item = &'a String>) -> Vars {
        let mut env = self.env.clone();
        for name in names {
            if let Some(value) = self.granted.get(name) {
                env.insert(name.clone(), value.clone());
            }
        }
        env
    }
}

pub struct Input<'a> {
    pub file: &'a Path,
    pub text: &'a str,
    pub scope: &'a Path,
    pub process: &'a Vars,
    pub vars: &'a Vars,
    pub probe: bool,
}

/// `500ms`, `30s`, `10m`, `2h`, or a plain number of seconds; in milliseconds.
pub fn duration_ms(v: &bp::Value) -> Option<u64> {
    if let Ok(n) = v.as_num() {
        return Some(n as u64 * 1000);
    }
    let s = v.as_str().ok()?;
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let n: u64 = s[..split].parse().ok()?;
    let unit = match &s[split..] {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    n.checked_mul(unit)
}

fn check(text: &str) -> Option<Check> {
    let (kind, rest) = text.split_once(':')?;
    let rest = rest.trim();
    Some(match kind {
        "tcp" => Check::Tcp(rest.parse().ok()?),
        "http" | "https" => {
            // Only plain HTTP can be probed.
            Some(text).filter(|t| t.starts_with("http://"))?;
            Check::Http(text.to_owned())
        }
        "cmd" if !rest.is_empty() => Check::Cmd(rest.to_owned()),
        "log" if !rest.is_empty() => Check::Log(rest.to_owned()),
        "file" if !rest.is_empty() => Check::File(rest.into()),
        _ => return None,
    })
}

/// The attributes of one block, taken one by one so leftovers are reported.
struct Fields<'a> {
    what: String,
    left: BTreeMap<&'a str, &'a Attr>,
    known: Vec<&'static str>,
}

impl<'a> Fields<'a> {
    fn new(block: &'a Block) -> Fields<'a> {
        Fields {
            what: match &block.name {
                Some(n) => format!("{} \"{n}\"", block.kind),
                None => block.kind.clone(),
            },
            left: block.attrs.iter().map(|a| (a.key.as_str(), a)).collect(),
            known: Vec::new(),
        }
    }

    fn take<T>(
        &mut self,
        key: &'static str,
        want: &str,
        problems: &mut Vec<String>,
        read: impl Fn(&bp::Value) -> Option<T>,
    ) -> Option<T> {
        self.known.push(key);
        let attr = self.left.remove(key)?;
        let out = read(&attr.value);
        if out.is_none() {
            problems.push(format!(
                "line {}: {}: `{key}` must be {want}",
                attr.line, self.what
            ));
        }
        out
    }

    fn finish(self, problems: &mut Vec<String>) {
        for attr in self.left.values() {
            problems.push(format!(
                "line {}: {} has no `{}`; it takes {}",
                attr.line,
                self.what,
                attr.key,
                self.known.join(", ")
            ));
        }
    }
}

/// Say which line a problem is on, where the message does not already.
fn locate(problem: &mut String, blocks: &[Block]) {
    if problem.contains("line ") {
        return;
    }
    let block = |kind: &str, name: &str| {
        blocks
            .iter()
            .rev()
            .find(|b| b.kind == kind && b.name.as_deref() == Some(name))
            .map(|b| b.line)
    };
    let attr = |key: &str| {
        blocks
            .iter()
            .filter(|b| b.kind == "env")
            .flat_map(|b| &b.attrs)
            .find(|a| a.key == key)
            .map(|a| a.line)
    };
    let quoted = || problem.split('"').nth(1);
    let word = |at: usize| problem.split_whitespace().nth(at);
    let line = if problem.starts_with("production ") {
        quoted().and_then(|n| block("production", n))
    } else if problem.starts_with("house ") {
        quoted().and_then(|n| block("house", n))
    } else if problem.starts_with("variable ") {
        word(1).and_then(|n| block("variable", n))
    } else if problem.starts_with("required variable ") {
        attr("require")
    } else if problem.starts_with("tool ") {
        attr("tools")
    } else if problem.starts_with("anchor ") {
        attr("anchors")
    } else if let Some(names) = problem.strip_prefix("`after` goes round in a circle: ") {
        block("production", names.split(", ").next().unwrap_or(""))
    } else {
        None
    };
    if let Some(line) = line {
        *problem = format!("line {line}: {problem}");
    }
}

/// Order productions so each follows what it waits for, or name the cycle.
fn order(mut left: Vec<Production>, problems: &mut Vec<String>) -> Vec<Production> {
    let mut out: Vec<Production> = Vec::new();
    while !left.is_empty() {
        let ready = left
            .iter()
            .position(|p| p.after.iter().all(|a| !left.iter().any(|l| &l.name == a)));
        match ready {
            Some(i) => out.push(left.remove(i)),
            None => {
                let names: Vec<&str> = left.iter().map(|p| p.name.as_str()).collect();
                problems.push(format!(
                    "`after` goes round in a circle: {}",
                    names.join(", ")
                ));
                out.append(&mut left);
            }
        }
    }
    out
}

pub fn build(input: Input) -> Result<(Plan, Resolved), Vec<String>> {
    let file = input.file.display().to_string();
    let blocks = bp::parse(input.text).map_err(|e| vec![format!("{file}: {e}")])?;
    let dir = input.file.parent().unwrap_or(input.scope);
    let mut problems = Vec::new();

    let mut spec = env::Spec::for_scope(input.scope).map_err(|e| vec![e])?;
    for block in blocks.iter().filter(|b| b.kind == "env") {
        // The scope's own h1.bp is already in.
        if input.file != input.scope.join("h1.bp")
            && let Err(e) = spec.add(block, dir, &file)
        {
            problems.push(e);
        }
    }
    let resolved = env::resolve(env::Request {
        scope: input.scope,
        process: input.process,
        spec: &spec,
        probe: input.probe,
    });
    problems.extend(resolved.problems.iter().cloned());
    let secret = |name: &str| resolved.vars.get(name).is_some_and(|v| v.secret);
    // No secret is in it: a block gets one only by listing it.
    let mut base_env = resolved.child_env();
    base_env.retain(|name, _| !secret(name));

    // Variables first, so every later string can use them.
    let mut vars = input.vars.clone();
    // Every reference must name something: an empty string is never guessed.
    let mut texts: Vec<(usize, &bp::Value)> = blocks
        .iter()
        .filter(|b| b.kind != "env")
        .flat_map(|b| b.attrs.iter().map(|a| (a.line, &a.value)))
        .collect();
    while let Some((line, value)) = texts.pop() {
        match value {
            bp::Value::Str(s) => {
                bp::expand(s, |name| {
                    let missing = if let Some(v) = name.strip_prefix("env.") {
                        if secret(v) {
                            problems.push(format!(
                                "line {line}: ${{{name}}} is a secret; list it in `secrets`"
                            ));
                        }
                        !secret(v) && !base_env.contains_key(v)
                    } else if let Some(v) = name.strip_prefix("var.") {
                        !blocks
                            .iter()
                            .any(|b| b.kind == "variable" && b.name.as_deref() == Some(v))
                    } else {
                        false
                    };
                    if missing {
                        problems.push(format!("line {line}: ${{{name}}} is not set"));
                    }
                    None
                });
            }
            bp::Value::List(items) => texts.extend(items.iter().map(|v| (line, v))),
            bp::Value::Map(pairs) => texts.extend(pairs.iter().map(|(_, v)| (line, v))),
            _ => {}
        }
    }
    for block in blocks.iter().filter(|b| b.kind == "variable") {
        let Some(name) = block.name.clone() else {
            problems.push(format!("line {}: variable needs a name", block.line));
            continue;
        };
        let mut f = Fields::new(block);
        let default = f.take("default", "a string", &mut problems, |v| {
            v.as_str().ok().map(str::to_owned)
        });
        f.finish(&mut problems);
        match (vars.contains_key(&name), default) {
            (true, _) => {}
            (false, Some(d)) => {
                // A default may itself name the scope or the environment.
                let d = bp::expand(&d, |n| match n.strip_prefix("env.") {
                    Some(v) => Some(base_env.get(v).cloned().unwrap_or_default()),
                    None if n == "scope" => Some(input.scope.display().to_string()),
                    None => None,
                });
                vars.insert(name, d);
            }
            (false, None) => problems.push(format!("variable {name} has no value; use --var")),
        }
    }
    for name in input.vars.keys() {
        let declared = |b: &Block| b.kind == "variable" && b.name.as_deref() == Some(name);
        if !blocks.iter().any(declared) {
            problems.push(format!("--var {name}: the plan has no such variable"));
        }
    }
    let scope_text = input.scope.display().to_string();
    let fill = |text: &str| {
        bp::expand(text, |name| {
            if name == "scope" {
                Some(scope_text.clone())
            } else if let Some(v) = name.strip_prefix("var.") {
                vars.get(v).cloned()
            } else {
                name.strip_prefix("env.")
                    .map(|v| base_env.get(v).cloned().unwrap_or_default())
            }
        })
    };
    let string = |v: &bp::Value| v.as_str().ok().map(fill);
    let strings = |v: &bp::Value| {
        v.as_strings()
            .ok()
            .map(|l| l.iter().map(|s| fill(s)).collect::<Vec<_>>())
    };
    let pairs = |v: &bp::Value| {
        v.as_pairs()
            .ok()
            .map(|l| l.into_iter().map(|(k, v)| (k, fill(&v))).collect::<Vars>())
    };
    // A number, or a string from a variable that holds one.
    let number = |v: &bp::Value| match v {
        bp::Value::Str(s) => fill(s).parse().ok(),
        v => v.as_num().ok().and_then(|n| u32::try_from(n).ok()),
    };

    let mut deny = vec!["claude".to_owned(), "anthropic".to_owned()];
    let mut spawn_every_ms = 1000;
    for block in blocks.iter().filter(|b| b.kind == "defaults") {
        let mut f = Fields::new(block);
        if let Some(list) = f.take("deny", "a list of strings", &mut problems, strings) {
            deny = list;
        }
        if let Some(ms) = f.take("spawn_every", "a duration", &mut problems, duration_ms) {
            spawn_every_ms = ms;
        }
        f.finish(&mut problems);
    }

    let mut embedder: Option<crate::recall::Embedder> = None;
    let mut embedder_seen = false;
    for block in blocks.iter().filter(|b| b.kind == "embedder") {
        let second = embedder_seen;
        embedder_seen = true;
        if !crate::recall::ENABLED {
            problems.push(format!(
                "line {}: embedder: {}",
                block.line,
                crate::recall::OFF
            ));
        }
        if second {
            problems.push(format!("line {}: embedder is declared twice", block.line));
        }
        let mut f = Fields::new(block);
        let has_url = f.left.contains_key("url");
        let has_model = f.left.contains_key("model");
        let has_dim = f.left.contains_key("dim");
        let url = f.take("url", "a string", &mut problems, string);
        let model = f.take("model", "a string", &mut problems, string);
        let dim = f.take("dim", "a number", &mut problems, number);
        let units = f.take("units", "true or false", &mut problems, |v| match v {
            bp::Value::Bool(b) => Some(*b),
            _ => None,
        });
        f.finish(&mut problems);
        if !has_url {
            problems.push(format!("line {}: embedder: `url` is required", block.line));
        }
        if !has_model {
            problems.push(format!(
                "line {}: embedder: `model` is required",
                block.line
            ));
        }
        if !has_dim {
            problems.push(format!("line {}: embedder: `dim` is required", block.line));
        }
        let url_ok = match &url {
            Some(u) if !u.starts_with("http://") => {
                problems.push(format!(
                    "line {}: embedder: `url` must start with \"http://\"",
                    block.line
                ));
                false
            }
            Some(_) => true,
            None => false,
        };
        let dim_ok = match dim {
            Some(0) => {
                problems.push(format!(
                    "line {}: embedder: `dim` must be at least 1",
                    block.line
                ));
                false
            }
            Some(_) => true,
            None => false,
        };
        if !second
            && url_ok
            && dim_ok
            && let (Some(url), Some(model), Some(dim)) = (url, model, dim)
        {
            embedder = Some(crate::recall::Embedder {
                url,
                model,
                dim: dim as usize,
                units: units.unwrap_or(false),
            });
        }
    }

    // A command must exist, and must not be something this plan forbids.
    let command =
        |what: &str, argv: &mut Vec<String>, cwd: &Path, env: &Vars, problems: &mut Vec<String>| {
            if let Some(word) = deny.iter().find(|w| {
                let w = w.to_lowercase();
                argv.iter().any(|a| a.to_lowercase().contains(&w))
                    || env.values().any(|v| v.to_lowercase() == w)
            }) {
                problems.push(format!(
                    "{what}: `{word}` is denied here (defaults {{ deny }})"
                ));
            }
            let Some(program) = argv.first_mut() else {
                problems.push(format!("{what}: `run` is empty"));
                return;
            };
            let path = env.get("PATH").map(String::as_str).unwrap_or("");
            let given = if program.contains('/') {
                cwd.join(&*program).display().to_string()
            } else {
                program.clone()
            };
            match env::which(&given, path) {
                Some(found) => *program = found.display().to_string(),
                None => problems.push(format!("{what}: no program `{program}`")),
            }
        };

    // The secrets a block asks for by name.
    let listed = |f: &mut Fields, block: &Block, what: &str, problems: &mut Vec<String>| {
        let line = block
            .attrs
            .iter()
            .find(|a| a.key == "secrets")
            .map_or(block.line, |a| a.line);
        let names = f
            .take("secrets", "a list of strings", problems, strings)
            .unwrap_or_default();
        for name in &names {
            if !secret(name) || env::is_leak(name) {
                problems.push(format!(
                    "line {line}: {what}: `{name}` is not a secret variable of this scope"
                ));
            }
        }
        names
    };

    let mut houses: Vec<House> = Vec::new();
    for block in blocks.iter().filter(|b| b.kind == "house") {
        let Some(name) = block.name.clone() else {
            problems.push(format!("line {}: house needs a name", block.line));
            continue;
        };
        let what = format!("house \"{name}\"");
        let mut f = Fields::new(block);
        let mut run = f
            .take("run", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let mut acp = f
            .take("acp", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let sessions_given = f.take("sessions", "a number", &mut problems, number);
        let allow = f
            .take("allow", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let slots = f
            .take("slots", "a number", &mut problems, number)
            .unwrap_or(1);
        let house_env = f
            .take("env", "a map of strings", &mut problems, pairs)
            .unwrap_or_default();
        let secrets = listed(&mut f, block, &what, &mut problems);
        let fail = f.take("fail", "a list of strings", &mut problems, strings);
        let compact = f.take("compact", "a string", &mut problems, string);
        let cooldown = f.take("cooldown", "a duration", &mut problems, duration_ms);
        let bare = f.take("bare", "true or false", &mut problems, |v| match v {
            bp::Value::Bool(b) => Some(*b),
            _ => None,
        });
        let bunker = f.take("bunker", "true or false", &mut problems, |v| match v {
            bp::Value::Bool(b) => Some(*b),
            _ => None,
        });
        let read = f
            .take("read", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let write = f
            .take("write", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let probe = f.take(
            "probe",
            "tcp:PORT, http://... or cmd:...",
            &mut problems,
            |v| {
                check(&fill(v.as_str().ok()?))
                    .filter(|c| matches!(c, Check::Tcp(_) | Check::Http(_) | Check::Cmd(_)))
            },
        );
        f.finish(&mut problems);
        let mut all = base_env.clone();
        all.extend(house_env.clone());
        if run.is_empty() == acp.is_empty() {
            problems.push(format!("{what}: give it exactly one of `run` or `acp`"));
        }
        if acp.is_empty() && sessions_given.is_some() {
            problems.push(format!("{what}: `sessions` is only for an `acp` house"));
        }
        if acp.is_empty() && !allow.is_empty() {
            problems.push(format!("{what}: `allow` is only for an `acp` house"));
        }
        if !acp.is_empty() && (bunker == Some(true) || !read.is_empty() || !write.is_empty()) {
            problems.push(format!(
                "{what}: `bunker`, `read` and `write` are only for a `run` house"
            ));
        }
        let sessions = if acp.is_empty() {
            0
        } else {
            sessions_given.unwrap_or(10)
        };
        if !acp.is_empty() && sessions == 0 {
            problems.push(format!("{what}: `sessions` must be at least 1"));
        }
        if !run.is_empty() {
            command(&what, &mut run, input.scope, &all, &mut problems);
        }
        if !acp.is_empty() {
            command(&what, &mut acp, input.scope, &all, &mut problems);
        }
        if houses.iter().any(|h| h.name == name) {
            problems.push(format!("{what} is declared twice"));
        }
        houses.push(House {
            name,
            run,
            acp,
            sessions,
            allow,
            slots,
            env: house_env,
            fail: fail.unwrap_or_else(|| {
                [
                    "rate limit",
                    "Too Many Requests",
                    "communication failed",
                    "quota exceeded",
                    "Not logged in",
                    "Connection error",
                    "fetch failed",
                    "ECONNREFUSED",
                    "Unknown provider",
                    "usage limit reached",
                    "hit your usage limit",
                    "credit limit reached",
                    "out of credits",
                    "server overloaded",
                    "api overloaded",
                    "overloaded_error",
                    "rate_limit",
                    "invalid api key",
                    "oauth token expired",
                    "401 unauthorized",
                ]
                .map(String::from)
                .to_vec()
            }),
            compact,
            bare: bare.unwrap_or(true),
            bunker,
            read,
            write,
            cooldown_s: cooldown.map_or(120, |ms| ms / 1000),
            probe,
            secrets,
        });
    }

    let mut mcps: Vec<Mcp> = Vec::new();
    for block in blocks.iter().filter(|b| b.kind == "mcp") {
        let Some(name) = block.name.clone() else {
            problems.push(format!("line {}: mcp needs a name", block.line));
            continue;
        };
        let what = format!("mcp \"{name}\"");
        let mut f = Fields::new(block);
        let mut run = f
            .take("run", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let env = f
            .take("env", "a map of strings", &mut problems, pairs)
            .unwrap_or_default();
        let secrets = listed(&mut f, block, &what, &mut problems);
        let share = f
            .take(
                "share",
                "\"scope\" or \"unit\"",
                &mut problems,
                |v| match fill(v.as_str().ok()?).as_str() {
                    "scope" => Some(Share::Scope),
                    "unit" => Some(Share::Unit),
                    _ => None,
                },
            )
            .unwrap_or(Share::Auto);
        let calls = f
            .take("calls", "a number", &mut problems, number)
            .unwrap_or(8);
        let idle = f.take("idle", "a duration", &mut problems, duration_ms);
        let deny_list = f
            .take("deny", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        f.finish(&mut problems);
        if calls == 0 {
            problems.push(format!("{what}: `calls` must be at least 1"));
        }
        let mut all = base_env.clone();
        all.extend(env.clone());
        command(&what, &mut run, input.scope, &all, &mut problems);
        if mcps.iter().any(|m| m.name == name) {
            problems.push(format!("{what} is declared twice"));
        }
        mcps.push(Mcp {
            name,
            run,
            env,
            share,
            calls,
            idle_ms: idle.unwrap_or(10 * 60 * 1000),
            deny: deny_list,
            secrets,
        });
    }

    let mut productions: Vec<Production> = Vec::new();
    for block in blocks.iter().filter(|b| b.kind == "production") {
        let Some(name) = block.name.clone() else {
            problems.push(format!("line {}: production needs a name", block.line));
            continue;
        };
        let what = format!("production \"{name}\"");
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || "-_".contains(c))
        {
            problems.push(format!("{what}: names use letters, digits, - and _"));
        }
        if productions.iter().any(|p| p.name == name) {
            problems.push(format!("{what} is declared twice"));
        }
        let service = block.attrs.iter().any(|a| a.key == "run");
        let agent = block.attrs.iter().any(|a| a.key == "houses");
        let mut f = Fields::new(block);
        let after = f
            .take("after", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let cwd = f
            .take("cwd", "a string", &mut problems, string)
            .map_or_else(|| input.scope.to_path_buf(), |c| input.scope.join(c));
        if !cwd.is_dir() {
            problems.push(format!("{what}: no folder {}", cwd.display()));
        }
        let part = f.take("part", "a string", &mut problems, string);
        if part.as_deref() == Some("") {
            problems.push(format!("{what}: `part` is empty"));
        }
        let own_env = f
            .take("env", "a map of strings", &mut problems, pairs)
            .unwrap_or_default();
        let mcp = f
            .take("mcp", "a list of strings", &mut problems, strings)
            .unwrap_or_default();
        let secrets = listed(&mut f, block, &what, &mut problems);
        let mcp_line = block
            .attrs
            .iter()
            .find(|a| a.key == "mcp")
            .map_or(block.line, |a| a.line);
        if service && block.attrs.iter().any(|a| a.key == "mcp") {
            problems.push(format!(
                "line {mcp_line}: {what}: `mcp` is for agent productions, not services"
            ));
        }
        for m in &mcp {
            if !mcps.iter().any(|x| &x.name == m) {
                problems.push(format!("line {mcp_line}: {what}: no mcp \"{m}\""));
            }
        }
        let mut all = base_env.clone();
        all.extend(own_env.clone());

        let kind = match (service, agent) {
            (true, false) => {
                let mut run = f
                    .take("run", "a list of strings", &mut problems, strings)
                    .unwrap_or_default();
                let health = f
                    .take(
                        "health",
                        "tcp:PORT, http://..., cmd:..., log:... or file:...",
                        &mut problems,
                        |v| check(&fill(v.as_str().ok()?)),
                    )
                    .unwrap_or(Check::None);
                let restart = f.take("restart", "a number", &mut problems, number);
                let every = f.take("every", "a duration", &mut problems, duration_ms);
                let timeout = f.take("timeout", "a duration", &mut problems, duration_ms);
                command(&what, &mut run, &cwd, &all, &mut problems);
                Kind::Service(Service {
                    run,
                    health,
                    restart: restart.unwrap_or(3),
                    every_ms: every.unwrap_or(2000).max(100),
                    timeout_s: timeout.map_or(30, |ms| ms / 1000),
                })
            }
            (false, true) => {
                let ladder = f
                    .take("houses", "a list of strings", &mut problems, strings)
                    .unwrap_or_default();
                let has_units = f.left.contains_key("units");
                let units = f
                    .take("units", "a number", &mut problems, number)
                    .unwrap_or(1);
                let decide_map = f.take(
                    "decide",
                    "a map with house and question",
                    &mut problems,
                    pairs,
                );
                let decide = decide_map.map(|m| Decide {
                    house: m.get("house").cloned().unwrap_or_default(),
                    question: m
                        .get("question")
                        .cloned()
                        .unwrap_or_else(|| "Spawn more?".into()),
                });
                let has_decide = decide.is_some();
                let jobs = f
                    .take("jobs", "a string", &mut problems, string)
                    .and_then(|dir| {
                        if dir.trim().is_empty() {
                            problems.push(format!("{what}: `jobs` is empty"));
                            None
                        } else {
                            Some(input.file.parent().unwrap_or(input.scope).join(dir))
                        }
                    });
                if jobs.is_some() && has_units {
                    problems.push(format!("{what}: give it `units` or `jobs`, not both"));
                }
                if jobs.is_some() && has_decide {
                    problems.push(format!("{what}: give it `decide` or `jobs`, not both"));
                }
                if let Some(d) = &decide {
                    if has_units {
                        problems.push(format!("{what}: give it `units` or `decide`, not both"));
                    }
                    if d.house.is_empty() || !houses.iter().any(|x| x.name == d.house) {
                        problems.push(format!("{what}: decide: no house \"{}\"", d.house));
                    }
                }
                let review = f
                    .take(
                        "review",
                        "a map with house and question",
                        &mut problems,
                        pairs,
                    )
                    .map(|m| Decide {
                        house: m.get("house").cloned().unwrap_or_default(),
                        question: m
                            .get("question")
                            .cloned()
                            .unwrap_or_else(|| "Is the job done, and done well?".into()),
                    });
                if let Some(r) = &review {
                    if has_decide {
                        problems.push(format!("{what}: give it `decide` or `review`, not both"));
                    }
                    if r.house.is_empty() || !houses.iter().any(|x| x.name == r.house) {
                        problems.push(format!("{what}: review: no house \"{}\"", r.house));
                    }
                }
                let queue = f.take("queue", "a number", &mut problems, number);
                let brief = f
                    .take("brief", "a string", &mut problems, string)
                    .unwrap_or_default();
                let done = f.take("done", "file:... or cmd:...", &mut problems, |v| {
                    // Not `log:`: the brief itself is on the screen.
                    check(&fill(v.as_str().ok()?))
                        .filter(|c| matches!(c, Check::File(_) | Check::Cmd(_)))
                });
                let stall = f.take("stall", "a duration", &mut problems, duration_ms);
                let spin = f.take("spin", "a number", &mut problems, number);
                let drift = f.take("drift", "a number", &mut problems, number);
                let budget = f.take("budget", "a number of tokens", &mut problems, |v| {
                    v.as_num().ok().map(|n| n as u64)
                });
                let respawn = f.take("respawn", "a number", &mut problems, number);
                if brief.trim().is_empty() && jobs.is_none() {
                    problems.push(format!("{what}: units need a `brief`"));
                }
                if jobs.is_none() && (units == 0 || units > MAX_UNITS) {
                    problems.push(format!("{what}: `units` must be 1 to {MAX_UNITS}"));
                }
                if queue.is_some_and(|q| q == 0 || q > MAX_UNITS) {
                    problems.push(format!("{what}: `queue` must be 1 to {MAX_UNITS}"));
                }
                if ladder.is_empty() {
                    problems.push(format!("{what}: `houses` is empty"));
                }
                for h in &ladder {
                    match houses.iter().find(|x| &x.name == h) {
                        None => problems.push(format!("{what}: no house \"{h}\"")),
                        Some(x) if x.slots == 0 && ladder.len() == 1 => {
                            problems.push(format!("{what}: its only house \"{h}\" has no slots"));
                        }
                        Some(_) => {}
                    }
                }
                for h in ladder.iter().filter(|_| !secrets.is_empty()) {
                    if houses.iter().any(|x| &x.name == h && !x.acp.is_empty()) {
                        problems.push(format!(
                            "{what}: its units in house \"{h}\" share one process; \
                             list `secrets` on the house"
                        ));
                    }
                }
                let checked = done.is_some();
                Kind::Agent(Agent {
                    houses: ladder,
                    units: if jobs.is_some() {
                        0
                    } else if decide.is_some() {
                        1
                    } else {
                        units
                    },
                    queue: queue.unwrap_or_else(default_queue),
                    brief,
                    done,
                    stall_s: stall.map_or(600, |ms| ms / 1000),
                    spin: spin.unwrap_or(8),
                    drift: drift.unwrap_or(0),
                    budget,
                    // With a check, units keep coming until it passes, up to a safety cap.
                    respawn: respawn.unwrap_or(if checked { 20 } else { 2 }),
                    decide,
                    jobs,
                    review,
                })
            }
            _ => {
                problems.push(format!(
                    "{what}: give it `run` (a service) or `houses` (agent units), not both"
                ));
                continue;
            }
        };
        f.finish(&mut problems);
        productions.push(Production {
            name,
            after,
            part,
            cwd,
            env: own_env,
            mcp,
            secrets,
            kind,
        });
    }

    let mut observer: Option<Observer> = None;
    for block in blocks.iter().filter(|b| b.kind == "observer") {
        if observer.is_some() {
            problems.push(format!("line {}: observer is declared twice", block.line));
        }
        let mut f = Fields::new(block);
        let house = f
            .take("house", "a string", &mut problems, string)
            .unwrap_or_default();
        let question = f
            .take("question", "a string", &mut problems, string)
            .unwrap_or_else(|| "Is the milestone met?".into());
        let rounds = f
            .take("rounds", "a number", &mut problems, number)
            .unwrap_or(1);
        let validate = f.take("validate", "a string", &mut problems, string);
        let spawn_ms = f
            .take("spawn", "a duration", &mut problems, duration_ms)
            .unwrap_or(0);
        f.finish(&mut problems);
        if !houses.iter().any(|x| x.name == house) {
            problems.push(format!(
                "line {}: observer: no house \"{house}\"",
                block.line
            ));
        }
        if !(1..=3).contains(&rounds) {
            problems.push(format!("line {}: observer: `rounds` is 1 to 3", block.line));
        }
        if productions
            .iter()
            .any(|p| matches!(&p.kind, Kind::Agent(a) if a.jobs.is_some()))
        {
            problems.push(format!(
                "line {}: observer: a `jobs` production never finishes, so there is nothing to judge",
                block.line
            ));
        }
        observer = Some(Observer {
            house,
            question,
            rounds,
            validate,
            spawn_ms,
        });
    }

    for block in &blocks {
        if ![
            "env",
            "variable",
            "defaults",
            "embedder",
            "house",
            "mcp",
            "production",
            "observer",
        ]
        .contains(&block.kind.as_str())
        {
            problems.push(format!(
                "line {}: unknown block `{}`; blocks are env, variable, defaults, embedder, house, mcp, production, observer",
                block.line, block.kind
            ));
        }
    }
    for p in &productions {
        for a in &p.after {
            match productions.iter().find(|x| &x.name == a) {
                None => problems.push(format!("production \"{}\": no production \"{a}\"", p.name)),
                Some(x) if matches!(&x.kind, Kind::Agent(a) if a.jobs.is_some()) => {
                    problems.push(format!(
                        "production \"{}\": `after` cannot name \"{a}\", a `jobs` production never finishes",
                        p.name
                    ));
                }
                Some(x)
                    if matches!(p.kind, Kind::Service(_)) && matches!(x.kind, Kind::Agent(_)) =>
                {
                    problems.push(format!(
                        "production \"{}\": a service cannot wait for agent units",
                        p.name
                    ));
                }
                Some(_) => {}
            }
        }
    }
    let mut productions = order(productions, &mut problems);
    // Services always build before agents.
    productions.sort_by_key(|p| matches!(p.kind, Kind::Agent(_)));

    if !problems.is_empty() {
        for problem in &mut problems {
            locate(problem, &blocks);
        }
        return Err(problems);
    }
    let tools: Vec<String> = resolved
        .tools
        .iter()
        .filter(|(_, t)| t.path.is_some())
        .map(|(name, t)| {
            let version = t.version.split_whitespace().find(|w| {
                w.trim_start_matches('v')
                    .starts_with(|c: char| c.is_ascii_digit())
            });
            match version {
                Some(v) => format!("{name} {}", v.trim_end_matches(',')),
                None => name.clone(),
            }
        })
        .collect();
    let mut told = Vec::new();
    let mut names: Vec<&String> = spec
        .set
        .iter()
        .map(|(k, ..)| k)
        .chain(&spec.require)
        .collect();
    names.sort_unstable();
    names.dedup();
    let plain: Vec<String> = names
        .iter()
        .filter_map(|n| resolved.vars.get_key_value(n.as_str()))
        .filter(|(n, v)| !v.secret && !["PATH", "HOME"].contains(&n.as_str()))
        .map(|(n, v)| format!("{n}={}", v.value))
        .collect();
    if !plain.is_empty() {
        told.push(format!(
            "Already set in your environment: {}",
            plain.join("  ")
        ));
    }
    let usable: Vec<&str> = resolved
        .anchors
        .iter()
        .filter(|(_, status)| matches!(status.as_str(), "ok" | "warn"))
        .map(|(account, _)| account.as_str())
        .collect();
    if spec.anchors.is_empty() && !usable.is_empty() {
        told.push(format!(
            "Forge accounts logged in here (anchor wires git to them): {}",
            usable.join(", ")
        ));
    }
    if !spec.anchors.is_empty() {
        told.push(format!(
            "Forge account to use (anchor already wires git to it): {}",
            spec.anchors.join(", ")
        ));
    }
    let values = resolved.child_env();
    let listed: std::collections::BTreeSet<&String> = houses
        .iter()
        .flat_map(|h| &h.secrets)
        .chain(mcps.iter().flat_map(|m| &m.secrets))
        .chain(productions.iter().flat_map(|p| &p.secrets))
        .collect();
    let granted: Vars = listed
        .iter()
        .filter_map(|n| values.get_key_value(*n))
        .map(|(n, v)| (n.clone(), v.clone()))
        .collect();
    let locked = listed
        .iter()
        .filter(|n| resolved.vars.get(**n).is_some_and(|v| v.locked))
        .map(|n| (*n).clone())
        .collect();
    let withheld = resolved
        .vars
        .keys()
        .filter(|n| secret(n) && !env::is_leak(n) && !listed.contains(n))
        .cloned()
        .collect();
    let digest = {
        use sha2::{Digest, Sha256};
        Sha256::digest(input.text)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let plan = Plan {
        file: input.file.to_path_buf(),
        scope: input.scope.to_path_buf(),
        env: base_env,
        houses,
        mcps,
        embedder,
        observer,
        productions,
        spawn_every_ms,
        tools: tools.join(", "),
        briefing: told.join("\n"),
        secrets: resolved.secret_values(),
        vars: input.vars.clone(),
        granted,
        withheld,
        locked,
        digest,
    };
    Ok((plan, resolved))
}
