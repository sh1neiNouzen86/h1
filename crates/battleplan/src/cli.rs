//! The battleplan command line (`h1 up`, `h1 check`, ...).
//!
//! check | plan | graph | preview | up | down | runs | trace. Core functions take an already-built
//! `Plan`/`Resolved` plus a `LabRunner` trait object; the load -> pick -> plan wrappers
//! are thin and separate, so tests drive the cores with a hand-built plan and a fake lab.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};

use crate::diag::{Diagnostics, Severity};
use crate::manifest::{EdgeKind, Manifest, Node, PickInfo};
use crate::pick::{PickDecision, PickRequest, Picker, Resolved, Via};
use crate::plan::{OpenStep, Plan, PlanOpts};
use crate::spec::{Harness, RenderCtx, Spec, Team, Vault};

pub fn check_line(harnesses: usize, teams: usize) -> String {
    format!("ok: {harnesses} harnesses, {teams} teams")
}

/// Build the preview JSON for an already-loaded spec and team. Never picks a
/// model through system-one, never fetches a vault secret, never expands
/// `${env.*}` and writes nothing: the document is returned as a string.
pub fn preview_core(
    spec: &Spec,
    team: &Team,
    prefix: Option<String>,
    detached: bool,
) -> Result<String, String> {
    let opts = crate::preview::PreviewOpts {
        prefix,
        detached,
        check_cwd: true,
    };
    let preview = crate::preview::build_preview(spec, &team.name, &opts);
    serde_json::to_string_pretty(&preview)
        .map(|s| s + "\n")
        .map_err(|e| err(&e.to_string()))
}

pub fn parse_vars(items: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for item in items {
        let (name, value) = item
            .split_once('=')
            .ok_or_else(|| format!("--var expects NAME=VALUE, got {item:?}"))?;
        if name.is_empty() {
            return Err(format!("--var expects a non-empty NAME, got {item:?}"));
        }
        out.insert(name.to_string(), value.to_string());
    }
    Ok(out)
}

pub fn select_team<'a>(teams: &'a [Team], name: Option<&str>) -> Result<&'a Team, String> {
    let names = teams
        .iter()
        .map(|t| t.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    match name {
        Some(want) => teams
            .iter()
            .find(|t| t.name == want)
            .ok_or_else(|| format!("unknown team {want:?} (teams: {names})")),
        None => match teams {
            [only] => Ok(only),
            [] => Err("no teams defined".to_string()),
            _ => Err(format!("multiple teams defined ({names}); pass --team")),
        },
    }
}

pub fn resolved_for<'a>(resolved: &'a [Resolved], harness: &str) -> Option<&'a Resolved> {
    resolved.iter().find(|r| r.harness == harness)
}

fn provenance_long(r: &Resolved) -> String {
    let base = match r.via {
        Via::SystemOne => r
            .rule
            .as_ref()
            .map(|rule| format!("via system-one {rule}"))
            .unwrap_or_else(|| "via system-one".to_string()),
        Via::Fallback => r
            .rule
            .as_ref()
            .map(|rule| format!("via fallback {rule}"))
            .unwrap_or_else(|| "via fallback".to_string()),
        Via::Pinned => "pinned".to_string(),
    };
    if r.reason.is_empty() {
        base
    } else {
        format!("{base}: {}", r.reason)
    }
}

fn provenance_short(r: &Resolved) -> String {
    match r.via {
        Via::SystemOne => r
            .rule
            .as_ref()
            .map(|rule| format!("system-one {rule}"))
            .unwrap_or_else(|| "system-one".to_string()),
        Via::Fallback => r
            .rule
            .as_ref()
            .map(|rule| format!("fallback {rule}"))
            .unwrap_or_else(|| "fallback".to_string()),
        Via::Pinned => "pinned".to_string(),
    }
}

pub fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty()
        && word.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '_' | '-' | '.' | '/' | ':' | '=' | ',' | '+' | '%' | '@' | '$' | '{' | '}'
                )
        });
    if safe {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

pub fn shell_line(step: &OpenStep) -> String {
    let mut out = String::from("h1");
    for arg in &step.argv {
        out.push(' ');
        out.push_str(&shell_quote(&arg.display()));
    }
    out
}

pub fn render_diags(diags: &Diagnostics) -> String {
    let mut out = String::new();
    for d in &diags.0 {
        let sev = match d.severity {
            Severity::Error => "Error",
            Severity::Warning => "Warning",
        };
        out.push_str(&format!(
            "{sev}: {}\n\n  on {} line {}",
            d.summary, d.file, d.line
        ));
        if let Some(ctx) = &d.context {
            out.push_str(&format!(", in {ctx}"));
        }
        out.push_str(&format!(":\n\n{}\n", d.detail));
        if let Some(hint) = &d.hint {
            out.push_str(&format!("\n{hint}\n"));
        }
        out.push('\n');
    }
    out
}

pub fn plan_output(plan: &Plan, resolved: &[Resolved]) -> String {
    plan_output_for(plan, resolved, None)
}

/// `plan_output` plus a `# lifecycle` comment under each harness that declares hooks.
pub fn plan_output_for(plan: &Plan, resolved: &[Resolved], spec: Option<&Spec>) -> String {
    let mut out = String::new();
    for step in &plan.steps {
        match resolved_for(resolved, &step.harness) {
            Some(r) => out.push_str(&format!(
                "# harness {}: {} ({})\n",
                step.harness,
                step.model,
                provenance_long(r)
            )),
            None => out.push_str(&format!("# harness {}: {}\n", step.harness, step.model)),
        }
        if let Some(record) = spec
            .and_then(|s| s.harness(&step.harness))
            .and_then(|h| h.lifecycle_record())
        {
            out.push_str(&format!("# lifecycle {}: {record}\n", step.harness));
        }
        out.push_str(&shell_line(step));
        out.push('\n');
    }
    out
}

pub fn plan_json(plan: &Plan, resolved: &[Resolved]) -> Value {
    let steps: Vec<Value> = plan.steps.iter().map(|step| {
        let r = resolved_for(resolved, &step.harness);
        json!({"harness": step.harness, "name": step.name, "role": step.role, "parent": step.parent, "model": step.model, "via": r.map(|x| x.via.as_str()), "rule": r.and_then(|x| x.rule.clone()), "reason": r.map(|x| x.reason.clone()), "argv": step.argv.iter().map(|t| t.display()).collect::<Vec<_>>()})
    }).collect();
    json!({"team": plan.team, "root": plan.root, "steps": steps, "edges": plan.edges})
}

fn node_line(step: &OpenStep, resolved: &[Resolved]) -> String {
    match resolved_for(resolved, &step.harness) {
        Some(r) => format!(
            "{}  [{}]  {}  ({})",
            step.name,
            step.role,
            r.display_model(),
            provenance_short(r)
        ),
        None => format!("{}  [{}]  {}  (pinned)", step.name, step.role, step.model),
    }
}

/// Draws the subtree under `parent`, depth first, children in plan order. An explicit stack of
/// (children, next child, prefix) replaces the recursion: a long chain of parents is team data
/// and must not be able to overflow the stack.
fn append_children(
    out: &mut String,
    plan: &Plan,
    resolved: &[Resolved],
    parent: &str,
    prefix: &str,
    visited: &mut HashSet<String>,
) {
    let children_of = |name: &str, visited: &HashSet<String>| -> Vec<&OpenStep> {
        plan.steps
            .iter()
            .filter(|s| s.parent.as_deref() == Some(name) && !visited.contains(&s.name))
            .collect()
    };
    let mut stack = vec![(children_of(parent, visited), 0usize, prefix.to_owned())];
    while let Some((kids, at, prefix)) = stack.last_mut() {
        let Some(kid) = kids.get(*at).copied() else {
            stack.pop();
            continue;
        };
        let last = *at + 1 == kids.len();
        *at += 1;
        visited.insert(kid.name.clone());
        out.push_str(prefix);
        out.push_str(if last {
            "\u{2514}\u{2500}\u{25b6} "
        } else {
            "\u{251c}\u{2500}\u{25b6} "
        });
        out.push_str(&node_line(kid, resolved));
        out.push('\n');
        let next = format!("{}{}", prefix, if last { "    " } else { "\u{2502}   " });
        let below = children_of(&kid.name, visited);
        stack.push((below, 0, next));
    }
}

pub fn graph_output(team: &Team, plan: &Plan, resolved: &[Resolved]) -> String {
    let root_step = plan.steps.iter().find(|s| s.name == plan.root);
    let root_label = root_step
        .map(|s| s.harness.clone())
        .unwrap_or_else(|| plan.root.clone());
    let mut out = format!("team {} (root {})\n", team.name, root_label);
    let mut visited: HashSet<String> = HashSet::new();
    if let Some(root) = root_step {
        visited.insert(root.name.clone());
        out.push_str(&node_line(root, resolved));
        out.push('\n');
        let root_name = root.name.clone();
        append_children(&mut out, plan, resolved, &root_name, "", &mut visited);
    }
    for step in &plan.steps {
        if !visited.contains(&step.name) {
            visited.insert(step.name.clone());
            out.push_str(&node_line(step, resolved));
            out.push('\n');
            let name = step.name.clone();
            append_children(&mut out, plan, resolved, &name, "", &mut visited);
        }
    }
    let member: Vec<_> = plan
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Member)
        .collect();
    if !member.is_empty() {
        out.push_str("member edges:\n");
        for e in member {
            out.push_str(&format!("{} -> {} (member)\n", e.from, e.to));
        }
    }
    out
}

pub fn parse_list_names(text: &str) -> Result<HashSet<String>, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| format!("h1 list --json: invalid JSON: {e}"))?;
    let items: Vec<Value> = match value {
        Value::Array(a) => a,
        Value::Object(o) => ["sessions", "entries", "items", "labs"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_array).cloned())
            .ok_or_else(|| "h1 list --json: unexpected shape".to_string())?,
        _ => return Err("h1 list --json: unexpected shape".to_string()),
    };
    Ok(items
        .iter()
        .filter_map(|it| match it {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) => o.get("name").and_then(Value::as_str).map(str::to_string),
            _ => None,
        })
        .collect())
}

pub trait LabRunner {
    fn list_names(&self) -> Result<HashSet<String>, String>;
    /// `env` is passed in the process environment of `h1 open` (and so reaches the hosted program);
    /// secrets travel only this way, never in `argv`.
    fn open(
        &self,
        argv: &[String],
        env: &[(String, String)],
        log_path: &Path,
    ) -> Result<(), String>;
    fn stop(&self, name: &str) -> Result<(), String>;
    /// Free every resource recorded against `run` (`h1 release --run RUN`) and return what it
    /// printed. Idempotent: a run with nothing left frees nothing. Runners that own no resources
    /// keep the default.
    fn release(&self, run: &str) -> Result<String, String> {
        let _ = run;
        Ok(String::new())
    }
    /// Run one `h1` command for a lifecycle hook step and return what it printed. A runner that
    /// cannot reach h1 refuses, so hooks never run half-way.
    fn h1(&self, args: &[&str]) -> Result<String, String> {
        Err(format!(
            "this runner cannot run h1 commands, so the hook step `h1 {}` cannot run",
            args.first().copied().unwrap_or_default()
        ))
    }
}

#[derive(Debug, Clone)]
pub struct ProcessRunner {
    pub bin: PathBuf,
}

impl ProcessRunner {
    pub fn from_env() -> Self {
        let bin = std::env::var_os("H1_BIN")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("h1"));
        ProcessRunner { bin }
    }
    fn run_capture(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = std::process::Command::new(&self.bin);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let out = crate::vault::spawn_retrying(&mut cmd)
            .map_err(|e| format!("run {}: {e}", self.bin.display()))?
            .wait_with_output()
            .map_err(|e| format!("run {}: {e}", self.bin.display()))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(format!(
                "{} {} failed ({}): {}",
                self.bin.display(),
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

impl LabRunner for ProcessRunner {
    fn list_names(&self) -> Result<HashSet<String>, String> {
        parse_list_names(&self.run_capture(&["list", "--json"])?)
    }
    fn open(
        &self,
        argv: &[String],
        env: &[(String, String)],
        log_path: &Path,
    ) -> Result<(), String> {
        let file = std::fs::File::create(log_path)
            .map_err(|e| format!("create {}: {e}", log_path.display()))?;
        let file_err = file
            .try_clone()
            .map_err(|e| format!("clone {}: {e}", log_path.display()))?;
        let mut cmd = std::process::Command::new(&self.bin);
        cmd.args(argv)
            .envs(env.iter().cloned())
            .stdout(std::process::Stdio::from(file))
            .stderr(std::process::Stdio::from(file_err));
        let status = crate::vault::spawn_retrying(&mut cmd)
            .map_err(|e| format!("run {}: {e}", self.bin.display()))?
            .wait()
            .map_err(|e| format!("run {}: {e}", self.bin.display()))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "h1 open failed ({status}); see {}",
                log_path.display()
            ))
        }
    }
    fn stop(&self, name: &str) -> Result<(), String> {
        self.run_capture(&["stop", "-n", name]).map(|_| ())
    }
    fn release(&self, run: &str) -> Result<String, String> {
        self.run_capture(&["release", "--run", run])
    }
    fn h1(&self, args: &[&str]) -> Result<String, String> {
        self.run_capture(args)
    }
}

pub fn build_nodes(
    harnesses: &[Harness],
    plan: &Plan,
    resolved: &[Resolved],
) -> Result<Vec<Node>, String> {
    plan.steps
        .iter()
        .map(|step| {
            let r = resolved_for(resolved, &step.harness)
                .ok_or_else(|| format!("no model resolved for harness {}", step.harness))?;
            let declared = harnesses.iter().find(|h| h.name == step.harness);
            let tools = declared.map(|h| h.tools.clone()).unwrap_or_default();
            let owns = declared.map(|h| h.owns.clone()).unwrap_or_default();
            let done_when = declared.and_then(|h| h.done_when.clone());
            Ok(Node {
                owns,
                done_when,
                name: step.name.clone(),
                harness: step.harness.clone(),
                role: step.role.clone(),
                parent: step.parent.clone(),
                requested_model: r.requested.clone(),
                model: r.display_model(),
                model_label: r.label.clone(),
                pick: PickInfo {
                    via: r.via.as_str().to_string(),
                    rule: r.rule.clone(),
                    reason: r.reason.clone(),
                    degraded_level: r.degraded_level,
                },
                tools,
                vault_env: Vec::new(),
            })
        })
        .collect()
}

pub fn build_manifest(
    plan: &Plan,
    nodes: Vec<Node>,
    source: &str,
    run: &str,
    trace_dir: &Path,
    now_ms: u64,
) -> Manifest {
    Manifest {
        version: crate::manifest::VERSION,
        run: run.to_string(),
        team: plan.team.clone(),
        source: source.to_string(),
        root: plan.root.clone(),
        created_ms: now_ms,
        trace_dir: Some(trace_dir.display().to_string()),
        max_tokens: plan.max_tokens,
        nodes,
        edges: plan.edges.clone(),
    }
}

pub fn write_manifest_to(manifest: &Manifest, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.json", manifest.run));
    let tmp = dir.join(format!(".{}.tmp", manifest.run));
    let bytes = serde_json::to_vec_pretty(manifest).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename to {}: {e}", path.display()))?;
    Ok(path)
}

pub fn manifest_for_source<'a>(manifests: &'a [Manifest], source: &str) -> Option<&'a Manifest> {
    manifests
        .iter()
        .filter(|m| m.source == source)
        .max_by_key(|m| m.created_ms)
}

pub struct UpRequest<'a> {
    pub plan: &'a Plan,
    pub nodes: Vec<Node>,
    pub source: String,
    pub home: PathBuf,
    pub manifest_dir: PathBuf,
    pub run: String,
    pub now_ms: u64,
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// `${vault.NAME.KEY}` lookup (see `crate::vault::Vaults`). Errors never contain a secret.
    pub vault: &'a dyn Fn(&str, &str) -> Result<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpOutcome {
    pub run: String,
    pub run_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub output: String,
}

/// One rendered plan step: (argv, secret env pairs, vault-sourced env names).
type RenderedStep = (Vec<String>, Vec<(String, String)>, Vec<String>);

fn render_steps(req: &UpRequest) -> Result<(Vec<RenderedStep>, Vec<String>), String> {
    let models: HashMap<String, String> = req
        .nodes
        .iter()
        .map(|n| (n.harness.clone(), n.model.clone()))
        .collect();
    let model_fn = |h: &str| models.get(h).cloned();
    // Render every command BEFORE opening anything: a secret that cannot be fetched stops the run
    // with no lab opened. An `--env NAME=VALUE` pair whose value holds a `${vault.*}` or `${env.*}`
    // part is not put on the command line (every process can read argv); it is passed to
    // `h1 open` in its process environment, which the hosted program inherits.
    let mut rendered: Vec<RenderedStep> = Vec::new();
    let mut secret_values: Vec<String> = Vec::new();
    for step in &req.plan.steps {
        let ctx = RenderCtx {
            env: req.env,
            model: &model_fn,
            vault: req.vault,
        };
        let mut argv = Vec::new();
        let mut secret_env: Vec<(String, String)> = Vec::new();
        let mut vault_env: Vec<String> = Vec::new();
        let mut i = 0;
        while i < step.argv.len() {
            let t = &step.argv[i];
            let secret_pair = t.display() == "--env"
                && step.argv.get(i + 1).is_some_and(|n| {
                    n.has_vault() || n.0.iter().any(|p| matches!(p, crate::spec::Part::Env(_)))
                });
            if secret_pair {
                let from_vault = step.argv[i + 1].has_vault();
                let pair = step.argv[i + 1].render(&ctx).map_err(|e| {
                    format!(
                        "harness {}: {}",
                        step.harness,
                        crate::vault::scrub(&e, &secret_values)
                    )
                })?;
                let (name, value) = pair
                    .split_once('=')
                    .ok_or_else(|| format!("harness {}: malformed env entry", step.harness))?;
                secret_values.push(value.to_owned());
                if from_vault {
                    vault_env.push(name.to_owned());
                }
                secret_env.push((name.to_owned(), value.to_owned()));
                i += 2;
                continue;
            }
            argv.push(t.render(&ctx).map_err(|e| {
                format!(
                    "harness {}: {}",
                    step.harness,
                    crate::vault::scrub(&e, &secret_values)
                )
            })?);
            i += 1;
        }
        rendered.push((argv, secret_env, vault_env));
    }
    Ok((rendered, secret_values))
}

/// Dry-run for `up`: render every step (fetching every `${vault.*}` / `${env.*}` secret, so a
/// missing secret fails exactly as in `up`) but open nothing and write no manifest or run dir.
/// Per lab, in plan order: the lab name, its resolved model + via, and the sorted list of env
/// NAMES it would be set with — never a value.
pub fn up_dry_run_core(req: &UpRequest) -> Result<String, String> {
    let (rendered, _) = render_steps(req)?;
    let mut out = format!(
        "dry-run: {} labs, nothing opened, no manifest written\n",
        req.plan.steps.len()
    );
    for (step, (argv, secret_env, vault_env)) in req.plan.steps.iter().zip(rendered.iter()) {
        let node = req.nodes.iter().find(|n| n.harness == step.harness);
        let model = node
            .map(|n| n.model.as_str())
            .unwrap_or(step.model.as_str());
        let via = node.map(|n| n.pick.via.as_str()).unwrap_or("-");
        let mut names: Vec<(String, bool)> = secret_env
            .iter()
            .map(|(name, _)| (name.clone(), vault_env.contains(name)))
            .collect();
        let mut i = 0;
        while i + 1 < argv.len() {
            if argv[i] == "--env" {
                if let Some((name, _)) = argv[i + 1].split_once('=')
                    && !names.iter().any(|(n, _)| n == name)
                {
                    names.push((name.to_owned(), false));
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        names.sort_by(|a, b| a.0.cmp(&b.0));
        let names: Vec<String> = names
            .iter()
            .map(|(name, from_vault)| {
                if *from_vault {
                    format!("{name} (vault)")
                } else {
                    name.clone()
                }
            })
            .collect();
        let env = if names.is_empty() {
            "-".to_string()
        } else {
            names.join(", ")
        };
        out.push_str(&format!(
            "{}: model {} via {}, env {}\n",
            step.name, model, via, env
        ));
    }
    Ok(out)
}

pub fn up_core(req: &UpRequest, runner: &dyn LabRunner) -> Result<UpOutcome, String> {
    up_core_with_hooks(req, &crate::hooks::HookMap::new(), Path::new("."), runner)
}

/// `up_core` plus lifecycle hooks (keyed by harness label); `run` steps start in `cwd`.
pub fn up_core_with_hooks(
    req: &UpRequest,
    hooks: &crate::hooks::HookMap,
    cwd: &Path,
    runner: &dyn LabRunner,
) -> Result<UpOutcome, String> {
    crate::hooks::validate(hooks)?;
    let (rendered, mut secret_values) = render_steps(req)?;
    let live = runner.list_names()?;
    for step in &req.plan.steps {
        if live.contains(&step.name) {
            return Err(format!(
                "session {} is already running; stop it first or pass --prefix",
                step.name
            ));
        }
    }
    let run_dir = req.home.join("runs").join(&req.run);
    let trace_dir = run_dir.join("trace");
    std::fs::create_dir_all(&trace_dir)
        .map_err(|e| format!("create {}: {e}", trace_dir.display()))?;
    // Held until this `up` returns (the OS drops it if the process dies): while it is held, no
    // other invocation treats this run as interrupted.
    let _lease = take_lease(&run_dir)?;
    let mut nodes = req.nodes.clone();
    for (node, (_, _, vault_env)) in nodes.iter_mut().zip(rendered.iter()) {
        node.vault_env = vault_env.clone();
    }
    let manifest = build_manifest(
        req.plan,
        nodes,
        &req.source,
        &req.run,
        &trace_dir,
        req.now_ms,
    );
    let sessions: HashMap<String, String> = req
        .plan
        .steps
        .iter()
        .map(|s| (s.harness.clone(), s.name.clone()))
        .collect();
    let models: HashMap<String, String> = req
        .nodes
        .iter()
        .map(|n| (n.harness.clone(), n.model.clone()))
        .collect();
    let model_fn = |h: &str| models.get(h).cloned();
    let render = RenderCtx {
        env: req.env,
        model: &model_fn,
        vault: req.vault,
    };
    let hooks_of = |harness: &str, name: &str| -> Option<&crate::spec::LifecycleHook> {
        hooks.get(harness)?.iter().find(|h| h.name == name)
    };
    // The unmount calls are fixed now, from literal text, and kept for `down`: children first.
    let mut unmount = Vec::new();
    for step in req.plan.steps.iter().rev() {
        if let Some(hook) = hooks_of(&step.harness, "unmount") {
            let ctx = crate::hooks::Ctx {
                runner,
                run: &req.run,
                session: &step.name,
                sessions: &sessions,
                render: &render,
                cwd,
                secrets: &mut Vec::new(),
                journal: &run_dir,
                claims: Vec::new(),
            };
            unmount.extend(crate::hooks::unmount_calls(&ctx, hook)?);
        }
    }
    if !unmount.is_empty() {
        crate::hooks::write_atomic(&crate::hooks::unmount_path(&run_dir), &unmount)?;
    }
    let manifest_path = write_manifest_to(&manifest, &req.manifest_dir)?;
    let mut opened: Vec<String> = Vec::new();
    for (step, (argv, secret_env, _)) in req.plan.steps.iter().zip(rendered.iter()) {
        let mut ctx = crate::hooks::Ctx {
            runner,
            run: &req.run,
            session: &step.name,
            sessions: &sessions,
            render: &render,
            cwd,
            secrets: &mut secret_values,
            journal: &run_dir,
            claims: Vec::new(),
        };
        // setup, then open, then mount: the first failure rolls the whole run back.
        let result = (|| -> Result<(), (String, String)> {
            let mut env = secret_env.clone();
            if let Some(hook) = hooks_of(&step.harness, "setup") {
                env.extend(crate::hooks::setup(&mut ctx, hook).map_err(|e| ("setup".into(), e))?);
            }
            if let Some(hook) = hooks_of(&step.harness, "unmount") {
                let calls = crate::hooks::unmount_release_calls(&ctx, hook);
                crate::hooks::append_unmount(&run_dir, calls).map_err(|e| ("setup".into(), e))?;
            }
            let log_path = run_dir.join(format!("open-{}.log", step.name));
            runner
                .open(argv, &env, &log_path)
                .map_err(|e| ("open".into(), e))?;
            let _ = std::fs::remove_file(&log_path);
            opened.push(step.name.clone());
            if let Some(hook) = hooks_of(&step.harness, "mount") {
                crate::hooks::mount(&mut ctx, hook).map_err(|e| ("mount".into(), e))?;
            }
            Ok(())
        })();
        if let Err((phase, e)) = result {
            for name in opened.iter().rev() {
                let _ = runner.stop(name);
            }
            // Whatever the run claimed before the failure goes with it.
            let _ = crate::hooks::sweep_unrecorded(&run_dir, &req.run);
            crate::hooks::mark_all(&run_dir, &req.run, crate::journal::State::RollingBack);
            let released = runner.release(&req.run);
            if released.is_ok() {
                let _ = crate::hooks::close_journal(&run_dir, &req.run);
            }
            let _ = std::fs::remove_file(&manifest_path);
            let _ = std::fs::remove_file(crate::hooks::unmount_path(&run_dir));
            let mut e = crate::vault::scrub(&e, &secret_values);
            if let Err(r) = released {
                e.push_str(&format!("; releasing run {} also failed: {r}", req.run));
            }
            let _ = std::fs::write(
                run_dir.join("error.log"),
                format!("{phase} {} failed: {e}\n", step.name),
            );
            return Err(format!("{phase} failed for {}: {e}", step.name));
        }
    }
    crate::hooks::mark_all(&run_dir, &req.run, crate::journal::State::Running);
    let run_json = run_dir.join("run.json");
    std::fs::copy(&manifest_path, &run_json)
        .map_err(|e| format!("copy manifest to {}: {e}", run_json.display()))?;
    let mut output = format!("up: {} ({} labs)\n", req.run, req.plan.steps.len());
    output.push_str(&format!("close it: h1 down --run {}\n", req.run));
    Ok(UpOutcome {
        run: req.run.clone(),
        run_dir,
        manifest_path,
        output,
    })
}

// A completed teardown retains only the run id and a stable digest of the source path.
// This lets repeated `down` calls succeed without accepting unknown runs or persisting secrets.
fn released_dir(home: &Path) -> PathBuf {
    home.join("runs").join(".released")
}

fn source_digest(source: &str) -> String {
    // FNV-1a, fixed here rather than the standard library's version-dependent hasher.
    let mut hash = 0x6c62272e07bb014262b821756295c58du128;
    for byte in source.bytes() {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000000001000000000000000000013bu128);
    }
    format!("{hash:032x}")
}

fn mark_released(home: &Path, manifest: &Manifest) -> Result<(), String> {
    let dir = released_dir(home);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join(&manifest.run);
    // Written whole to a side file, then renamed over: a reader never sees a partial marker.
    let tmp = dir.join(format!(".{}.{}.tmp", manifest.run, std::process::id()));
    let value = format!(
        "{} {}",
        source_digest(&manifest.source),
        manifest.created_ms
    );
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(value.as_bytes())?;
        file.sync_all()
    });
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", path.display()));
    }
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(&dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn last_released(
    home: &Path,
    run: Option<&str>,
    source: Option<&str>,
) -> Result<Option<u64>, String> {
    let dir = released_dir(home);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {}: {e}", dir.display())),
    };
    let digest = source.map(source_digest);
    let mut latest = None;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read {}: {e}", dir.display()))?;
        // Side files of an unfinished marker write start with a dot.
        if entry.file_name().to_string_lossy().starts_with('.')
            || run.is_some_and(|run| entry.file_name() != run)
        {
            continue;
        }
        let path = entry.path();
        let value =
            std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let (hash, time) = value
            .split_once(' ')
            .ok_or_else(|| format!("invalid completion marker {}", path.display()))?;
        if hash.len() != 32 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("invalid completion marker {}", path.display()));
        }
        let created_ms = time
            .parse::<u64>()
            .map_err(|_| format!("invalid completion marker {}", path.display()))?;
        if digest.as_ref().is_none_or(|expected| expected == hash) {
            latest = Some(latest.map_or(created_ms, |previous: u64| previous.max(created_ms)));
        }
    }
    Ok(latest)
}

fn lease_path(run_dir: &Path) -> PathBuf {
    run_dir.join("lease")
}

fn open_lease(run_dir: &Path) -> Result<std::fs::File, String> {
    let path = lease_path(run_dir);
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| format!("open {}: {e}", path.display()))
}

fn take_lease(run_dir: &Path) -> Result<std::fs::File, String> {
    let file = open_lease(run_dir)?;
    file.try_lock()
        .map_err(|e| format!("run {} is busy: {e}", run_dir.display()))?;
    Ok(file)
}

/// Roll back every `up` that was interrupted: its manifest exists, it never finished (no
/// `run.json`), and no process holds its lease. Its sessions stop, what it claimed is released,
/// and its manifest goes, exactly as a failed `up` would have done. Returns one line per run.
pub fn heal_interrupted(
    runner: &dyn LabRunner,
    manifests: &[Manifest],
    manifest_dir: &Path,
    home: &Path,
) -> Vec<String> {
    let mut lines = Vec::new();
    for manifest in manifests {
        let run_dir = home.join("runs").join(&manifest.run);
        if run_dir.join("run.json").exists() || !run_dir.exists() {
            continue;
        }
        let Ok(lease) = open_lease(&run_dir) else {
            continue;
        };
        if lease.try_lock().is_err() {
            continue; // an `up` is still working on it
        }
        for node in manifest.nodes.iter().rev() {
            let _ = runner.stop(&node.name);
        }
        lines.extend(crate::hooks::sweep_unrecorded(&run_dir, &manifest.run));
        crate::hooks::mark_all(&run_dir, &manifest.run, crate::journal::State::RollingBack);
        if let Err(e) = runner.release(&manifest.run) {
            lines.push(format!(
                "interrupted run {} not recovered: release failed ({e})",
                manifest.run
            ));
            continue;
        }
        if let Err(e) = crate::hooks::close_journal(&run_dir, &manifest.run) {
            lines.push(format!("interrupted run {}: {e}", manifest.run));
        }
        let _ = std::fs::remove_file(crate::hooks::unmount_path(&run_dir));
        let _ = mark_released(home, manifest);
        for file in [
            format!("{}.json", manifest.run),
            format!("{}.events.jsonl", manifest.run),
        ] {
            let _ = std::fs::remove_file(manifest_dir.join(file));
        }
        let _ = std::fs::write(
            run_dir.join("error.log"),
            "up was interrupted; the next invocation stopped its sessions and released its resources\n",
        );
        lines.push(format!("recovered interrupted run {}", manifest.run));
    }
    lines
}

/// `heal_interrupted` over every run h1 knows, with h1's own manifest and home directories: what
/// `reap` and `doctor` call so any of up, down, reap or doctor recovers a killed `up`.
pub fn heal_known_runs(runner: &dyn LabRunner) -> Vec<String> {
    heal_interrupted(
        runner,
        &Manifest::list(),
        &crate::manifest::dir(),
        &h1_home(),
    )
}

pub fn down_core(
    manifest: &Manifest,
    runner: &dyn LabRunner,
    manifest_dir: &Path,
    home: &Path,
    purge: bool,
) -> Result<String, String> {
    let mut lines: Vec<String> = Vec::new();
    // Unmount first, while the sessions still run. It reports and never blocks what follows.
    lines.extend(crate::hooks::run_unmount(
        runner,
        &home.join("runs").join(&manifest.run),
    ));
    let mut failed = Vec::new();
    for node in manifest.nodes.iter().rev() {
        match runner.stop(&node.name) {
            Ok(()) => lines.push(format!("stopped {}", node.name)),
            Err(reason) => failed.push((node.name.clone(), reason)),
        }
    }
    if !failed.is_empty() {
        let live = runner
            .list_names()
            .map_err(|e| format!("verify stopped sessions: {e}"))?;
        for (name, reason) in failed {
            if live.contains(&name) {
                return Err(format!("could not stop {name}: {reason}"));
            }
            lines.push(format!("already gone: {name}"));
        }
    }
    // Sessions are down; free what the run claimed. A failure keeps the manifest, so the next
    // `down` retries; release is idempotent.
    let journal_dir = home.join("runs").join(&manifest.run);
    crate::hooks::mark_all(&journal_dir, &manifest.run, crate::journal::State::Stopping);
    let released = runner
        .release(&manifest.run)
        .map_err(|e| format!("release run {}: {e}", manifest.run))?;
    crate::hooks::close_journal(&journal_dir, &manifest.run)?;
    // Only `release` calls can be left in it, and the run's release just covered them.
    let _ = std::fs::remove_file(crate::hooks::unmount_path(&journal_dir));
    lines.extend(
        released
            .lines()
            .filter(|l| !l.trim().is_empty() && l.trim() != "no resources released")
            .map(str::to_owned),
    );
    let run_dir = home.join("runs").join(&manifest.run);
    if purge {
        if run_dir.exists() {
            std::fs::remove_dir_all(&run_dir)
                .map_err(|e| format!("remove {}: {e}", run_dir.display()))?;
        }
        lines.push(format!("purged {}", manifest.run));
    }
    // The completion record is durable before the manifest goes: a crash in between leaves both,
    // and the next `down` finds the manifest, stops nothing new and finishes the removal.
    mark_released(home, manifest)?;
    for file in [
        format!("{}.json", manifest.run),
        format!("{}.events.jsonl", manifest.run),
    ] {
        let path = manifest_dir.join(file);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove {}: {e}", path.display())),
        }
    }
    Ok(lines.join("\n") + "\n")
}

fn dotenv_path(vault: &Vault, base_dir: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let raw = vault.path.as_deref().unwrap_or(".env");
    crate::vault::resolve_vault_path(raw, base_dir, env).unwrap_or_else(|_| PathBuf::from(raw))
}

fn program_found(program: &str, env: &dyn Fn(&str) -> Option<String>) -> bool {
    let candidates = program_candidates(program, env);
    if program.contains('/') || (cfg!(windows) && program.contains('\\')) {
        return candidates.iter().any(|name| Path::new(name).is_file());
    }
    let Some(path) = env("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| candidates.iter().any(|name| dir.join(name).is_file()))
}

/// The file names `program` may have on disk. On Windows a bare name also matches with
/// each `PATHEXT` extension (`printf` is `printf.exe`), as process creation resolves it.
fn program_candidates(program: &str, env: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut names = vec![program.to_string()];
    if cfg!(windows) && Path::new(program).extension().is_none() {
        let pathext = env("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string());
        names.extend(
            pathext
                .split(';')
                .filter(|ext| !ext.is_empty())
                .map(|ext| format!("{program}{}", ext.to_ascii_lowercase())),
        );
    }
    names
}

/// One `(ready, reason)` presence verdict for a vault: nothing is fetched.
fn vault_presence(
    vault: &Vault,
    base_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> (bool, Option<String>) {
    // Readiness is derived from the PROVIDERS table in vault.rs: a provider in the table is
    // ready iff what it needs is present (the dotenv file, nothing for env, or its program on
    // PATH). Only a provider that is not in the table at all is "not available in this build".
    let Some(info) = crate::vault::provider(&vault.provider) else {
        return (
            false,
            Some(format!(
                "provider {:?} is not available in this build",
                vault.provider
            )),
        );
    };
    match info.name {
        "dotenv" => {
            let path = dotenv_path(vault, base_dir, env);
            match std::fs::read_to_string(&path) {
                Ok(_) => (true, None),
                Err(e) => (false, Some(format!("cannot read {}: {e}", path.display()))),
            }
        }
        "env" => (true, None),
        "store" => {
            let path = match crate::vault::store_file(vault.path.as_deref(), base_dir, env) {
                Ok(path) => path,
                Err(reason) => return (false, Some(reason)),
            };
            match std::fs::metadata(&path) {
                Ok(_) => (true, None),
                Err(_) => (
                    false,
                    Some(format!("cannot find the store at {}", path.display())),
                ),
            }
        }
        _ => {
            // CLI providers and `command`: a configured command override replaces the
            // provider's own program (tests point it at a fake CLI; users can pin a path).
            let program = crate::vault::vault_program(vault, info);
            let program = program.as_str();
            if program.is_empty() {
                return (false, Some("no command configured".to_string()));
            }
            if program_found(program, env) {
                (true, None)
            } else {
                (false, Some(format!("program {program} not found")))
            }
        }
    }
}

/// One vault's status verdicts, computed once and rendered either as the human lines of
/// [`vault_status_core`] or as the JSON object of [`vault_status_json_core`].
struct VaultStatus {
    name: String,
    provider: String,
    ready: bool,
    reason: Option<String>,
    program: Option<String>,
    keys: Vec<VaultKeyStatus>,
}

/// One declared key's status: `line` is the human verdict (`ok`, `missing` or
/// `error: ...`); `fetched` is `Some` only when the key was actually fetched.
struct VaultKeyStatus {
    name: String,
    line: String,
    fetched: Option<bool>,
}

/// The program a vault's provider needs on PATH: the configured `command` override's first
/// word, else the provider table's program. `None` when the provider needs no program
/// (`dotenv`, `env`), when no provider by that name exists, or when none is configured.
fn vault_program(vault: &Vault) -> Option<String> {
    let info = crate::vault::provider(&vault.provider)?;
    if info.name == "dotenv" || info.name == "env" {
        return None;
    }
    let program = crate::vault::vault_program(vault, info);
    if program.is_empty() {
        None
    } else {
        Some(program)
    }
}

/// Compute every vault/key verdict once. The returned bool is the `vault status` exit-code
/// contract: true — exit 0 — only when every vault is ready and every key line is ok (with
/// `fetch`, every key fetched). The third value is every fetched secret value, for scrubbing.
fn vault_status_report(
    spec: &Spec,
    base_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    command_env: Vec<(String, String)>,
    fetch: bool,
) -> (Vec<VaultStatus>, bool, Vec<String>) {
    let vaults = crate::vault::Vaults::new(&spec.vaults, base_dir.to_path_buf(), env)
        .with_command_env(command_env);
    let mut report = Vec::new();
    let mut all_ok = true;
    for vault in &spec.vaults {
        let (ready, reason) = vault_presence(vault, base_dir, env);
        if !ready {
            all_ok = false;
        }
        let mut keys = Vec::new();
        for (key, reference) in &vault.secrets {
            let line = if fetch {
                match vaults.get(&vault.name, key) {
                    Ok(_) => "ok".to_string(),
                    Err(e) => format!("error: {e}"),
                }
            } else {
                match vault.provider.as_str() {
                    "dotenv" => {
                        let path = dotenv_path(vault, base_dir, env);
                        match std::fs::read_to_string(&path) {
                            Ok(text) => {
                                let map = crate::vault::parse_dotenv(&text);
                                match map.get(reference) {
                                    Some(v) if !v.is_empty() => "ok".to_string(),
                                    _ => "missing".to_string(),
                                }
                            }
                            Err(e) => format!("error: cannot read {}: {e}", path.display()),
                        }
                    }
                    "env" => match env(reference) {
                        Some(v) if !v.is_empty() => "ok".to_string(),
                        _ => "missing".to_string(),
                    },
                    _ => {
                        let (ready, reason) = vault_presence(vault, base_dir, env);
                        if ready {
                            "ok".to_string()
                        } else {
                            format!("error: {}", reason.unwrap_or_default())
                        }
                    }
                }
            };
            if line != "ok" {
                all_ok = false;
            }
            keys.push(VaultKeyStatus {
                name: key.clone(),
                fetched: if fetch { Some(line == "ok") } else { None },
                line,
            });
        }
        report.push(VaultStatus {
            name: vault.name.clone(),
            provider: vault.provider.clone(),
            ready,
            reason,
            program: vault_program(vault),
            keys,
        });
    }
    (report, all_ok, vaults.values())
}

/// `h1 vault status`: one line per vault, then one line per declared secret key.
/// Without `fetch`, only presence is checked and no provider is run; with `fetch`, each key
/// is fetched and only its ok/error is printed. A value is never printed. The returned bool
/// is true only when every printed line is ok/ready.
pub fn vault_status_core(
    spec: &Spec,
    base_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    command_env: Vec<(String, String)>,
    fetch: bool,
) -> (String, bool) {
    let (report, all_ok, values) = vault_status_report(spec, base_dir, env, command_env, fetch);
    let mut out = String::new();
    for vault in &report {
        if vault.ready {
            out.push_str(&format!(
                "vault {} ({}): ready\n",
                vault.name, vault.provider
            ));
        } else {
            out.push_str(&format!(
                "vault {} ({}): not ready: {}\n",
                vault.name,
                vault.provider,
                vault.reason.clone().unwrap_or_default()
            ));
        }
        for key in &vault.keys {
            out.push_str(&format!("{} {}: {}\n", vault.name, key.name, key.line));
        }
    }
    if report.is_empty() {
        out.push_str("no vaults declared\n");
    }
    (crate::vault::scrub(&out, &values), all_ok)
}

/// `h1 vault status --json`: the same verdicts as [`vault_status_core`], as one JSON
/// object — {"vaults":[{"name","provider","ready","program","keys":[{"name","fetched"}]}]} —
/// where `program` is null when the provider needs none and `fetched` is null unless `fetch`
/// was passed. Names only: the object is scrubbed with every fetched value before returning,
/// so a secret value can never appear in it. The bool is the exit-code contract above.
pub fn vault_status_json_core(
    spec: &Spec,
    base_dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    command_env: Vec<(String, String)>,
    fetch: bool,
) -> (String, bool) {
    let (report, all_ok, values) = vault_status_report(spec, base_dir, env, command_env, fetch);
    let vaults: Vec<serde_json::Value> = report.iter().map(|vault| serde_json::json!({
        "name": vault.name,
        "provider": vault.provider,
        "ready": vault.ready,
        "program": vault.program,
        "keys": vault.keys.iter().map(|key| serde_json::json!({ "name": key.name, "fetched": key.fetched })).collect::<Vec<_>>(),
    })).collect();
    let out = serde_json::to_string(&serde_json::json!({ "vaults": vaults }))
        .unwrap_or_else(|_| "{\"vaults\":[]}".to_string())
        + "\n";
    (crate::vault::scrub(&out, &values), all_ok)
}

/// Pure declaration inventory for `h1 vault list`: one line per declared
/// secret key, `<vault>\t<provider>\t<key>`, sorted by vault then key; a vault
/// with no `secrets` map prints one line with key `-`. Reads only the validated
/// `Spec` — never fetches, never spawns a provider program, never reads env values.
pub fn vault_list_core(spec: &Spec) -> String {
    let mut vaults: Vec<&Vault> = spec.vaults.iter().collect();
    vaults.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.provider.cmp(&b.provider))
    });
    let mut out = String::new();
    for vault in vaults {
        if vault.secrets.is_empty() {
            out.push_str(&format!("{}\t{}\t-\n", vault.name, vault.provider));
            continue;
        }
        let mut keys: Vec<&str> = vault.secrets.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        for key in keys {
            out.push_str(&format!("{}\t{}\t{}\n", vault.name, vault.provider, key));
        }
    }
    out
}

pub fn format_age(age_ms: u64) -> String {
    let s = age_ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86_400)
    }
}

pub fn runs_output(manifests: &[Manifest], live: &HashSet<String>, now_ms: u64) -> String {
    if manifests.is_empty() {
        return "no runs\n".to_string();
    }
    let mut out = String::from("run  team  nodes  age\n");
    for m in manifests {
        let live_n = m.nodes.iter().filter(|n| live.contains(&n.name)).count();
        out.push_str(&format!(
            "{}  {}  {}/{}  {}\n",
            m.run,
            m.team,
            live_n,
            m.nodes.len(),
            format_age(now_ms.saturating_sub(m.created_ms))
        ));
    }
    out
}

pub fn trace_output(manifest: &Manifest) -> Result<String, String> {
    let trace_dir = manifest
        .trace_dir
        .as_deref()
        .ok_or_else(|| format!("run {} has no trace directory", manifest.run))?;
    let dir = Path::new(trace_dir);
    if !dir.is_dir() {
        return Err(format!("trace directory {} does not exist", dir.display()));
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("read {}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    let mut out = format!("run {} trace {}\n", manifest.run, dir.display());
    if files.is_empty() {
        out.push_str("no recordings\n");
        return Ok(out);
    }
    for f in &files {
        let size = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        let stem = f.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let node = manifest
            .nodes
            .iter()
            .find(|n| n.name == stem)
            .map(|n| n.name.clone())
            .unwrap_or_else(|| "-".to_string());
        let name = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
        out.push_str(&format!("{name}  {size} bytes  {node}\n"));
    }
    Ok(out)
}

fn err(msg: &str) -> String {
    format!("h1: {msg}")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// h1's home for run directories: `H1_HOME`, else `~/.h1`.
pub fn h1_home() -> PathBuf {
    if let Some(home) = std::env::var_os("H1_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".h1");
    }
    PathBuf::from(".h1")
}

fn new_run_id(team: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{team}-{}-{:04x}",
        now.as_secs(),
        (std::process::id() ^ now.subsec_nanos()) & 0xffff
    )
}

fn load_spec(file: &Path, vars: &[String]) -> Result<Spec, String> {
    if !file.is_file() {
        return Err(format!("cannot read {}: no such file", file.display()));
    }
    let overrides = parse_vars(vars).map_err(|e| err(&e))?;
    crate::load::load_file(file, &overrides).map_err(|e| format!("{e:#}"))
}

/// Format source text: parse only (no resolve/schema — formatting must work on any
/// syntactically valid file); parse errors render exactly as `check` renders them.
pub fn format_source(name: &str, src: &str) -> Result<String, String> {
    let file = crate::parser::parse(name, src).map_err(|d| d.render(src))?;
    Ok(crate::fmt::print(&file))
}

fn fmt_file(file: &Path, check: bool, write: bool) -> Result<String, String> {
    if !file.is_file() {
        return Err(err(&format!(
            "cannot read {}: no such file",
            file.display()
        )));
    }
    let src = std::fs::read_to_string(file)
        .map_err(|e| err(&format!("cannot read {}: {e}", file.display())))?;
    let formatted = format_source(&file.display().to_string(), &src)?;
    if check {
        if formatted == src {
            Ok(String::new())
        } else {
            Err(err(&format!("{} is not formatted", file.display())))
        }
    } else if write {
        if formatted != src {
            std::fs::write(file, &formatted)
                .map_err(|e| err(&format!("cannot write {}: {e}", file.display())))?;
        }
        Ok(String::new())
    } else {
        Ok(formatted)
    }
}

struct FailPicker {
    reason: String,
}
impl Picker for FailPicker {
    fn pick(&self, _request: &PickRequest) -> anyhow::Result<PickDecision> {
        anyhow::bail!(self.reason.clone())
    }
}

fn build_picker(spec: &Spec, battleplan_file: &Path) -> Box<dyn Picker> {
    let location = crate::pick::locate_system_one_detailed(Some(battleplan_file));
    match location.dir.clone() {
        Some(dir) => Box::new(crate::pick::SystemOnePicker {
            python: std::env::var("H1_PYTHON")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| crate::pick::default_python(&dir)),
            system_one_dir: dir,
            student: spec
                .system_one
                .as_ref()
                .and_then(|s| s.student.as_ref())
                .map(PathBuf::from),
            timeout_ms: 10_000,
        }),
        None => Box::new(FailPicker {
            reason: crate::pick::system_one_not_found_reason(&location),
        }),
    }
}

fn load_env_files(args: &FileArgs) -> Result<crate::envfile::EnvFiles, String> {
    crate::envfile::EnvFiles::load(&args.file, &args.env_file, !args.no_env_file)
        .map_err(|e| err(&e))
}

fn load_and_resolve(args: &FileArgs) -> Result<(Spec, Team, Vec<Resolved>), String> {
    let spec = load_spec(&args.file, &args.var)?;
    let team = select_team(&spec.teams, args.team.as_deref())
        .map_err(|e| err(&e))?
        .clone();
    let picker = build_picker(&spec, &args.file);
    let resolved =
        crate::pick::resolve_all(&spec, picker.as_ref()).map_err(|d| render_diags(&d))?;
    Ok((spec, team, resolved))
}

fn build_plan(
    spec: &Spec,
    team: &Team,
    resolved: &[Resolved],
    opts: PlanOpts,
) -> Result<Plan, String> {
    crate::plan::build(spec, &team.name, resolved, &opts).map_err(|d| render_diags(&d))
}

/// Refuses a team that would take the live session count past the limit, before anything opens.
/// The limit is `--max-sessions`, else `defaults.max_sessions`, else none.
fn check_budget(spec: &Spec, args: &FileArgs, live: usize, new: usize) -> Result<(), String> {
    let limit = args
        .max_sessions
        .or(spec.defaults.max_sessions.map(|n| n as usize));
    h1_reap::Budget {
        max_sessions: limit,
        max_tokens: None,
    }
    .check_plan(live, new)
    .map_err(|e| err(&format!("refusing to open anything: {e}")))
}

fn absolute_string(path: &Path) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

#[derive(Parser, Debug)]
#[command(
    name = "battleplan",
    version,
    about = "Bring a Battleplan (.bp) team up as h1 labs"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Args, Debug)]
pub struct FileArgs {
    /// Path to a .bp (Battleplan) file
    file: PathBuf,
    /// Team to use (default: the only team in the file)
    #[arg(long)]
    team: Option<String>,
    /// Prefix every session name with PREFIX-
    #[arg(long)]
    prefix: Option<String>,
    /// Override a variable, NAME=VALUE (repeatable)
    #[arg(long = "var", value_name = "NAME=VALUE")]
    var: Vec<String>,
    /// Open every lab detached
    #[arg(long)]
    detached: bool,
    /// Load extra env values from PATH (repeatable; earlier files win over later ones)
    #[arg(long = "env-file", value_name = "PATH")]
    env_file: Vec<PathBuf>,
    /// Do not load the implicit `.env` beside the .bp file
    #[arg(long)]
    no_env_file: bool,
    /// Refuse a team that would leave more than N sessions live (overrides `defaults.max_sessions`)
    #[arg(long, value_name = "N")]
    max_sessions: Option<usize>,
    /// Record N as the run's token limit for `h1 guard --run` (overrides `defaults.max_tokens`)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_tokens: Option<u64>,
}

#[derive(Args, Debug, Clone)]
pub struct PlanArgs {
    /// Path to a .bp file or declarative fleet manifest (h1.toml / h1.yaml).
    #[arg(value_name = "FILE")]
    pub file: Option<PathBuf>,
    /// Declarative fleet manifest path (`h1.toml` / `h1.yaml`).
    #[arg(
        short = 'f',
        long = "file",
        value_name = "PATH",
        conflicts_with = "file"
    )]
    pub manifest: Option<PathBuf>,
    /// Team to use (for .bp files; default: the only team in the file)
    #[arg(long)]
    pub team: Option<String>,
    /// Prefix every session name with PREFIX- (for .bp files)
    #[arg(long)]
    pub prefix: Option<String>,
    /// Override a variable, NAME=VALUE (repeatable, for .bp files)
    #[arg(long = "var", value_name = "NAME=VALUE")]
    pub var: Vec<String>,
    /// Open every lab detached (for .bp files)
    #[arg(long)]
    pub detached: bool,
    /// Load extra env values from PATH (repeatable, for .bp files)
    #[arg(long = "env-file", value_name = "PATH")]
    pub env_file: Vec<PathBuf>,
    /// Do not load the implicit `.env` beside the .bp file
    #[arg(long)]
    pub no_env_file: bool,
    /// Refuse a team that would leave more than N sessions live
    #[arg(long, value_name = "N")]
    pub max_sessions: Option<usize>,
    /// Record N as the run's token limit for `h1 guard --run`
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    pub max_tokens: Option<u64>,
    /// Emit one JSON document instead of text
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Validate a .bp file
    Check {
        #[command(flatten)]
        args: FileArgs,
    },
    /// Print a .bp file in canonical format
    Fmt {
        /// Path to a .bp (Battleplan) file
        file: PathBuf,
        /// Exit non-zero if the file is not already formatted (prints no formatted text)
        #[arg(long, conflicts_with = "write")]
        check: bool,
        /// Rewrite the file in place with its formatted form
        #[arg(long)]
        write: bool,
    },
    /// Diff desired declarative fleet (`h1.toml`/`h1.yaml`) vs live state, or print `.bp` open commands
    Plan(PlanArgs),
    /// Print a dry-run preview of a team as JSON: open nothing, pick nothing, fetch nothing
    Preview {
        #[command(flatten)]
        args: FileArgs,
    },
    /// Print the team graph as a tree
    Graph {
        #[command(flatten)]
        args: FileArgs,
    },
    /// Open every lab in a team (running setup and mount hooks) and write a run manifest; any failure rolls the run back
    Up {
        #[command(flatten)]
        args: FileArgs,
        /// Render and fetch secrets only: open nothing, write no manifest
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Run unmount hooks, stop every lab in a run (by .bp FILE or --run RUN) and release what it claimed
    Down {
        /// The .bp file the run was opened from
        file: Option<PathBuf>,
        /// Run id, as printed by `h1 up`
        #[arg(long)]
        run: Option<String>,
        /// Also delete the run directory, including its traces
        #[arg(long)]
        purge: bool,
    },
    /// Inspect the vaults of a .bp file
    Vault {
        #[command(subcommand)]
        action: VaultCmd,
    },
    /// List known runs
    Runs,
    /// List the recordings in a run's trace directory
    Trace {
        /// Run id, as printed by `h1 up`
        run: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum VaultCmd {
    /// One line per declared secret key: vault, provider, key name; never fetches, never spawns a provider
    List {
        /// Path to a .bp (Battleplan) file
        file: PathBuf,
    },
    /// One line per vault and per declared secret key; values are never printed.
    /// Exit code is 0 only when every vault is ready (and, with --fetch, every key fetches)
    Status {
        /// Path to a .bp (Battleplan) file
        file: PathBuf,
        /// Actually fetch each key (default: presence checks only)
        #[arg(long)]
        fetch: bool,
        /// Print one JSON object instead of the human lines (composable with --fetch)
        #[arg(long)]
        json: bool,
        /// Override a variable, NAME=VALUE (repeatable)
        #[arg(long = "var", value_name = "NAME=VALUE")]
        var: Vec<String>,
        /// Load extra env values from PATH (repeatable; earlier files win over later ones)
        #[arg(long = "env-file", value_name = "PATH")]
        env_file: Vec<PathBuf>,
        /// Do not load the implicit `.env` beside the .bp file
        #[arg(long)]
        no_env_file: bool,
    },
}

pub fn dispatch(command: Cmd) -> Result<String, String> {
    match command {
        Cmd::Check { args } => {
            load_env_files(&args)?;
            let spec = load_spec(&args.file, &args.var)?;
            Ok(format!(
                "{}\n",
                check_line(spec.harnesses.len(), spec.teams.len())
            ))
        }
        Cmd::Fmt { file, check, write } => fmt_file(&file, check, write),
        Cmd::Plan(plan_args) => {
            let file = plan_args
                .file
                .or(plan_args.manifest)
                .ok_or_else(|| err("missing .bp file path"))?;
            let args = FileArgs {
                file,
                team: plan_args.team,
                prefix: plan_args.prefix,
                var: plan_args.var,
                detached: plan_args.detached,
                env_file: plan_args.env_file,
                no_env_file: plan_args.no_env_file,
                max_sessions: plan_args.max_sessions,
                max_tokens: plan_args.max_tokens,
            };
            let (spec, team, resolved) = load_and_resolve(&args)?;
            let opts = PlanOpts {
                prefix: args.prefix.clone(),
                run: String::new(),
                trace_dir: None,
                detached: args.detached,
            };
            load_env_files(&args)?;
            let plan = build_plan(&spec, &team, &resolved, opts)?;
            check_budget(&spec, &args, 0, plan.steps.len())?;
            if plan_args.json {
                serde_json::to_string_pretty(&plan_json(&plan, &resolved))
                    .map(|s| s + "\n")
                    .map_err(|e| err(&e.to_string()))
            } else {
                Ok(plan_output_for(&plan, &resolved, Some(&spec)))
            }
        }
        Cmd::Preview { args } => {
            let spec = load_spec(&args.file, &args.var)?;
            let team = select_team(&spec.teams, args.team.as_deref())
                .map_err(|e| err(&e))?
                .clone();
            preview_core(&spec, &team, args.prefix.clone(), args.detached)
        }
        Cmd::Graph { args } => {
            let (spec, team, resolved) = load_and_resolve(&args)?;
            let opts = PlanOpts {
                prefix: args.prefix.clone(),
                run: String::new(),
                trace_dir: None,
                detached: args.detached,
            };
            load_env_files(&args)?;
            let plan = build_plan(&spec, &team, &resolved, opts)?;
            Ok(graph_output(&team, &plan, &resolved))
        }
        Cmd::Up { args, dry_run } => {
            let (spec, team, resolved) = load_and_resolve(&args)?;
            let home = h1_home();
            let healed = if dry_run {
                Vec::new()
            } else {
                heal_interrupted(
                    &ProcessRunner::from_env(),
                    &Manifest::list(),
                    &crate::manifest::dir(),
                    &home,
                )
            };
            let run = new_run_id(&team.name);
            let trace_dir = home.join("runs").join(&run).join("trace");
            let opts = PlanOpts {
                prefix: args.prefix.clone(),
                run: run.clone(),
                trace_dir: Some(trace_dir),
                detached: args.detached,
            };
            let mut plan = build_plan(&spec, &team, &resolved, opts)?;
            plan.max_tokens = args.max_tokens.or(plan.max_tokens);
            let runner = ProcessRunner::from_env();
            // A dry run opens nothing, so only the plan itself is counted; a real run adds what is live.
            let live = if dry_run {
                0
            } else {
                runner.list_names()?.len()
            };
            check_budget(&spec, &args, live, plan.steps.len())?;
            let nodes = build_nodes(&spec.harnesses, &plan, &resolved).map_err(|e| err(&e))?;
            let env_files = load_env_files(&args)?;
            let real_env = |name: &str| std::env::var(name).ok();
            let env_fn = |name: &str| env_files.lookup(name, &real_env);
            let base_dir = std::path::Path::new(&absolute_string(&args.file))
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let hook_dir = base_dir.clone();
            let vaults = crate::vault::Vaults::new(&spec.vaults, base_dir, &env_fn)
                .with_command_env(env_files.command_env());
            let vault_fn = |vault: &str, key: &str| vaults.get(vault, key);
            let hooks: crate::hooks::HookMap = plan
                .steps
                .iter()
                .filter_map(|step| {
                    let h = spec.harness(&step.harness)?;
                    (!h.hooks.is_empty()).then(|| (h.name.clone(), h.hooks.clone()))
                })
                .collect();
            let source = absolute_string(&args.file);
            let created_ms = last_released(&home, None, Some(&source))
                .map_err(|e| err(&e))?
                .map_or_else(now_ms, |previous| now_ms().max(previous.saturating_add(1)));
            let req = UpRequest {
                plan: &plan,
                nodes,
                source,
                home,
                manifest_dir: crate::manifest::dir(),
                run,
                now_ms: created_ms,
                env: &env_fn,
                vault: &vault_fn,
            };
            if dry_run {
                crate::hooks::validate(&hooks).map_err(|e| err(&e))?;
                up_dry_run_core(&req).map_err(|e| err(&crate::vault::scrub(&e, &vaults.values())))
            } else {
                up_core_with_hooks(&req, &hooks, &hook_dir, &runner)
                    .map(|o| {
                        let mut out: String = healed.iter().map(|l| format!("{l}\n")).collect();
                        out.push_str(&o.output);
                        out
                    })
                    .map_err(|e| err(&crate::vault::scrub(&e, &vaults.values())))
            }
        }
        Cmd::Vault { action } => match action {
            VaultCmd::List { file } => {
                let spec = load_spec(&file, &[])?;
                Ok(vault_list_core(&spec))
            }
            VaultCmd::Status {
                file,
                fetch,
                json,
                var,
                env_file,
                no_env_file,
            } => {
                let spec = load_spec(&file, &var)?;
                let env_files = crate::envfile::EnvFiles::load(&file, &env_file, !no_env_file)
                    .map_err(|e| err(&e))?;
                let real_env = |name: &str| std::env::var(name).ok();
                let env_fn = |name: &str| env_files.lookup(name, &real_env);
                let base_dir = std::path::Path::new(&absolute_string(&file))
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                if json {
                    let (out, ok) = vault_status_json_core(
                        &spec,
                        &base_dir,
                        &env_fn,
                        env_files.command_env(),
                        fetch,
                    );
                    if ok {
                        Ok(out)
                    } else {
                        // A failed JSON run still puts its JSON on stdout (it is the
                        // machine-readable result); only the human message goes to stderr.
                        print!("{out}");
                        let _ = std::io::stdout().flush();
                        Err(err("vault status: not all vaults are ready"))
                    }
                } else {
                    let (out, ok) = vault_status_core(
                        &spec,
                        &base_dir,
                        &env_fn,
                        env_files.command_env(),
                        fetch,
                    );
                    if ok { Ok(out) } else { Err(out) }
                }
            }
        },
        Cmd::Down { file, run, purge } => {
            let home = h1_home();
            let healed = heal_interrupted(
                &ProcessRunner::from_env(),
                &Manifest::list(),
                &crate::manifest::dir(),
                &home,
            );
            for line in &healed {
                eprintln!("{line}");
            }
            let manifests = Manifest::list();
            let manifest = match (&run, &file) {
                (Some(r), _) => match manifests.iter().find(|m| &m.run == r).cloned() {
                    Some(manifest) => manifest,
                    None if last_released(&home, Some(r), None)
                        .map_err(|e| err(&e))?
                        .is_some() =>
                    {
                        return Ok(format!("already down: {r}\n"));
                    }
                    None => return Err(err(&format!("unknown run {r}"))),
                },
                (None, Some(f)) => {
                    let source = absolute_string(f);
                    let latest_released =
                        last_released(&home, None, Some(&source)).map_err(|e| err(&e))?;
                    match manifest_for_source(&manifests, &source).cloned() {
                        Some(manifest)
                            if latest_released
                                .is_none_or(|released| manifest.created_ms > released) =>
                        {
                            manifest
                        }
                        _ if latest_released.is_some() => {
                            return Ok(format!("already down: {source}\n"));
                        }
                        _ => return Err(err(&format!("no run found for {source}"))),
                    }
                }
                (None, None) => return Err(err("down needs a FILE or --run RUN")),
            };
            let runner = ProcessRunner::from_env();
            down_core(&manifest, &runner, &crate::manifest::dir(), &home, purge)
                .map_err(|e| err(&e))
        }
        Cmd::Runs => {
            let manifests = Manifest::list();
            let live = ProcessRunner::from_env().list_names().unwrap_or_default();
            Ok(runs_output(&manifests, &live, now_ms()))
        }
        Cmd::Trace { run } => {
            let manifests = Manifest::list();
            let manifest = manifests
                .iter()
                .find(|m| m.run == run)
                .ok_or_else(|| err(&format!("unknown run {run}")))?;
            trace_output(manifest).map_err(|e| err(&e))
        }
    }
}

/// Run one parsed command with `main`'s exact output/exit semantics: output
/// to stdout, exit 0; errors to stderr, exit 1. Callers (h1's `execute`) must
/// return this code as-is rather than wrapping it in their own error
/// reporting, so the `h1: ` prefix and the vault-status
/// JSON-on-stdout-on-failure behaviour survive.
pub fn run(command: Cmd) -> i32 {
    match dispatch(command) {
        Ok(out) => {
            print!("{out}");
            let _ = std::io::stdout().flush();
            0
        }
        Err(msg) => {
            eprint!("{msg}");
            if !msg.ends_with('\n') {
                eprintln!();
            }
            1
        }
    }
}

/// Process exit code: 0 ok, 1 error (2 is clap's usage error).
/// Parses `args` (argv[0] included) with the battleplan clap parser;
/// the standalone `battleplan` bin calls this.
pub fn main_from<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> i32 {
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) => {
            let code = e.exit_code();
            let _ = e.print();
            return code;
        }
    };
    run(cli.command)
}

pub fn main() -> i32 {
    main_from(std::env::args_os())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn team(name: &str) -> Team {
        Team {
            name: name.to_string(),
            root: "commander".to_string(),
            members: vec![],
            graph: true,
            line: 1,
        }
    }

    #[test]
    fn cli_helpers() {
        // check_line_counts
        assert_eq!(check_line(2, 1), "ok: 2 harnesses, 1 teams");
        // fmt_source_canonicalises_and_is_idempotent
        let out = format_source("t.bp", "battleplan 1\nx   =    1 // trail\n").unwrap();
        assert_eq!(out, "battleplan 1\nx = 1 // trail\n");
        assert_eq!(format_source("t.bp", &out).unwrap(), out);
        // fmt_source_parse_error_is_rendered
        let e = format_source("t.bp", "battleplan 1\nx = \n").unwrap_err();
        assert!(e.contains("Error"), "{e}");
        // parse_vars_ok_and_bad
        let v = parse_vars(&["A=1".to_string(), "B=x=y".to_string()]).unwrap();
        assert_eq!(v.get("B").unwrap(), "x=y");
        assert!(parse_vars(&["A".to_string()]).is_err());
        assert!(parse_vars(&["=1".to_string()]).is_err());
        // select_team_cases
        let one = vec![team("default")];
        assert_eq!(select_team(&one, None).unwrap().name, "default");
        assert!(
            select_team(&one, Some("nope"))
                .unwrap_err()
                .contains("default")
        );
        let two = vec![team("a"), team("b")];
        assert!(select_team(&two, None).unwrap_err().contains("a, b"));
        // shell_quote_cases
        assert_eq!(shell_quote("pi"), "pi");
        assert_eq!(shell_quote("${env.X}"), "${env.X}");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote(""), "''");
        // format_age_units
        assert_eq!(format_age(5_000), "5s");
        assert_eq!(format_age(180_000), "3m");
        assert_eq!(format_age(7_200_000), "2h");
        assert_eq!(format_age(172_800_000), "2d");
        // parse_list_names_shapes
        let a = parse_list_names("[{\"name\":\"x\"}]").unwrap();
        assert!(a.contains("x"));
        let b = parse_list_names("{\"sessions\":[\"z\"]}").unwrap();
        assert!(b.contains("z"));
        assert!(parse_list_names("nope").is_err());
    }
}
