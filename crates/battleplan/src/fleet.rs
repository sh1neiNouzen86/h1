//! Terraform-style declarative fleet specification (`h1.toml` / `h1.yaml`),
//! DAG validator, topological startup/teardown planner, and deterministic diff/drift engine.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Top-level declarative fleet manifest (`h1.toml` or `h1.yaml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FleetSpec {
    /// Optional fleet name (defaults to file stem or `"default"`).
    #[serde(default)]
    pub name: Option<String>,
    /// Target nodes (`local`, `omarchy`, `bourbon`, ...). `"local"` is implicitly available.
    #[serde(default)]
    pub nodes: BTreeMap<String, NodeSpec>,
    /// Desired agent sessions keyed by unique session name.
    #[serde(default)]
    pub agents: BTreeMap<String, AgentSpec>,
    /// Directed/symmetric relations between agents (`supervises`, `depends_on`, `pairs_with`, `parent`).
    #[serde(default)]
    pub relations: Vec<RelationSpec>,
    /// Fleet-wide default guard budget/auto-healing policy.
    #[serde(default)]
    pub guards: Option<GuardSpec>,
}

/// Transport definition for a fleet node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeSpec {
    /// `"local" | "ssh" | "bourbon" | "http"`
    #[serde(default = "default_transport")]
    pub transport: String,
    /// Hostname, Tailscale address, or SSH alias (e.g. `omarchy`, `bourbon`, `100.110.90.117`).
    #[serde(default)]
    pub host: Option<String>,
    /// Optional SSH username override.
    #[serde(default)]
    pub user: Option<String>,
    /// Optional SSH or HTTP port.
    #[serde(default)]
    pub port: Option<u16>,
    /// Optional remote `h1` binary path (defaults to `"h1"`).
    #[serde(default)]
    pub h1_bin: Option<String>,
    /// Optional HTTP endpoint URL for `transport = "http"` (e.g. `http://127.0.0.1:7431`).
    #[serde(default)]
    pub url: Option<String>,
    /// Environment variable name holding bearer auth token for HTTP/WebSocket transport.
    #[serde(default)]
    pub token_env: Option<String>,
}

fn default_transport() -> String {
    "local".to_owned()
}

/// Desired state of a single agent session in the fleet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSpec {
    /// Target node name from `[nodes]` (defaults to `"local"`).
    #[serde(default = "default_node")]
    pub node: String,
    /// Agent adapter kind: `agy | claude | codex | pi | opencode | droid | cmd`.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Explicit command argv (required when `kind = "cmd"`, or overrides adapter launch args).
    #[serde(default)]
    pub command: Vec<String>,
    /// Primary model identifier (e.g. `gemini-4-neon`, `anthropic/claude-sonnet`).
    #[serde(default)]
    pub model: Option<String>,
    /// Ordered fallback models for daemon-native auto-failover.
    #[serde(default)]
    pub fallback_models: Vec<String>,
    /// Working directory on the target node.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Tactical role (`commander`, `worker`, `reviewer`, ...).
    #[serde(default)]
    pub role: Option<String>,
    /// Initial prompt delivered via bracketed paste after launch.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Environment variables passed to the session.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// TCP ports claimed via `h1-ports` / resources for this agent.
    #[serde(default)]
    pub ports: Vec<u16>,
    /// Restart policy: `"never" | "on_failure" | "always"`.
    #[serde(default = "default_restart_policy")]
    pub restart_policy: String,
    /// Per-agent guard override (falls back to fleet `[guards]`).
    #[serde(default)]
    pub guard: Option<GuardSpec>,
    /// Terminal columns (default 150).
    #[serde(default = "default_cols")]
    pub cols: u16,
    /// Terminal rows (default 40).
    #[serde(default = "default_rows")]
    pub rows: u16,
}

fn default_node() -> String {
    "local".to_owned()
}
fn default_kind() -> String {
    "cmd".to_owned()
}
fn default_restart_policy() -> String {
    "on_failure".to_owned()
}
fn default_cols() -> u16 {
    150
}
fn default_rows() -> u16 {
    40
}

/// Directed or symmetric relation between two agents in the fleet.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RelationSpec {
    pub from: String,
    /// `"parent" | "supervises" | "depends_on" | "pairs_with"`
    pub kind: String,
    pub to: String,
    #[serde(default)]
    pub cascade: bool,
}

/// Guard thresholds and breach policy (`[guards]` or `[agents.<name>.guard]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GuardSpec {
    /// Human duration string (e.g. `"30m"`, `"60s"`) or milliseconds.
    #[serde(default)]
    pub stall_limit: Option<String>,
    #[serde(default)]
    pub spin_limit: Option<String>,
    #[serde(default)]
    pub soft_ctx_pct: Option<f32>,
    #[serde(default)]
    pub max_ctx_pct: Option<f32>,
    #[serde(default)]
    pub zero_diff_limit: Option<String>,
    #[serde(default)]
    pub max_restarts: Option<u32>,
    /// `"nudge" | "renew" | "failover" | "stop"`
    #[serde(default)]
    pub on_breach: Option<String>,
    #[serde(default)]
    pub nudge_text: Option<String>,
}

/// Parse human durations (`500ms`, `10s`, `5m`, `1h`, or plain seconds) into milliseconds.
pub fn parse_duration_ms(text: &str) -> Result<u64> {
    let t = text.trim();
    if let Some(ms) = t.strip_suffix("ms") {
        return ms
            .trim()
            .parse::<u64>()
            .map_err(|_| anyhow!("invalid duration {text:?}"));
    }
    let (digits, unit) = match t.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((at, _)) => t.split_at(at),
        None => (t, "s"),
    };
    let count: u64 = digits
        .parse()
        .map_err(|_| anyhow!("invalid duration {text:?}: use 500ms, 10s, 5m, 1h"))?;
    let mult = match unit {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => anyhow::bail!("invalid duration unit in {text:?}: use ms, s, m, or h"),
    };
    Ok(count.saturating_mul(mult))
}

/// Validated topological execution order computed from the fleet DAG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFleet {
    /// Agents ordered so every dependency (`depends_on`) and supervisor (`parent`/`supervises`)
    /// starts BEFORE its dependents/subordinates.
    pub startup_order: Vec<String>,
    /// Exact reverse of `startup_order` for clean `h1 destroy`.
    pub teardown_order: Vec<String>,
}

/// Observed live state of a single agent on its node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveAgent {
    pub name: String,
    pub node: String,
    /// `"working" | "idle" | "asking" | "stalled" | "dead" | "gone"`
    pub state: String,
    pub running: bool,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub ctx_pct: Option<f32>,
    pub command: Vec<String>,
}

/// Snapshot of live fleet reality across all referenced nodes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveFleet {
    pub agents: BTreeMap<String, LiveAgent>,
    pub relations: BTreeSet<RelationSpec>,
}

/// Persisted managed fleet state (`fleet.state.json`) written atomically on `apply`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FleetStateFile {
    pub version: u32,
    pub fleet_name: String,
    pub manifest_path: String,
    pub updated_ms: u64,
    pub agents: BTreeMap<String, ManagedAgentState>,
    pub relations: Vec<RelationSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManagedAgentState {
    pub name: String,
    pub node: String,
    pub kind: String,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub ports: Vec<u16>,
}

/// Single planned reconciliation action (`+`, `~`, `!`, `-`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PlanAction {
    Create {
        name: String,
        node: String,
        kind: String,
        model: Option<String>,
    },
    Heal {
        name: String,
        node: String,
        reason: String,
    },
    Update {
        name: String,
        node: String,
        reasons: Vec<String>,
    },
    Destroy {
        name: String,
        node: String,
        reason: String,
    },
    RelationAdd {
        relation: RelationSpec,
    },
    RelationRemove {
        relation: RelationSpec,
    },
}

/// A single detected drift finding for `h1 drift`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftItem {
    pub target: String,
    pub node: String,
    pub kind: String,
    pub detail: String,
}

/// Complete deterministic plan produced by `compute_plan`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPlan {
    pub fleet_name: String,
    pub startup_order: Vec<String>,
    pub teardown_order: Vec<String>,
    pub actions: Vec<PlanAction>,
    pub drifts: Vec<DriftItem>,
}

impl FleetPlan {
    pub fn is_noop(&self) -> bool {
        self.actions.is_empty()
    }

    pub fn has_drift(&self) -> bool {
        !self.drifts.is_empty()
    }

    /// Render a Terraform-style human diff (`+ create`, `~ update/renew`, `! drift/heal`, `- destroy`).
    pub fn render_text(&self) -> String {
        if self.actions.is_empty() {
            return format!(
                "No changes. Fleet {:?} matches desired state.\n",
                self.fleet_name
            );
        }
        let mut out = format!("Fleet plan for {:?}:\n\n", self.fleet_name);
        let (mut creates, mut updates, mut heals, mut destroys, mut rels) = (0, 0, 0, 0, 0);
        for action in &self.actions {
            match action {
                PlanAction::Create {
                    name,
                    node,
                    kind,
                    model,
                } => {
                    creates += 1;
                    let m = model
                        .as_deref()
                        .map(|m| format!(" model={m}"))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "  + create  agent.{name} (node={node} kind={kind}{m})\n"
                    ));
                }
                PlanAction::Update {
                    name,
                    node,
                    reasons,
                } => {
                    updates += 1;
                    out.push_str(&format!(
                        "  ~ update  agent.{name} (node={node}: {})\n",
                        reasons.join(", ")
                    ));
                }
                PlanAction::Heal { name, node, reason } => {
                    heals += 1;
                    out.push_str(&format!(
                        "  ! heal    agent.{name} (node={node}: {reason})\n"
                    ));
                }
                PlanAction::Destroy { name, node, reason } => {
                    destroys += 1;
                    out.push_str(&format!(
                        "  - destroy agent.{name} (node={node}: {reason})\n"
                    ));
                }
                PlanAction::RelationAdd { relation } => {
                    rels += 1;
                    out.push_str(&format!(
                        "  + relation {} {} {}\n",
                        relation.from, relation.kind, relation.to
                    ));
                }
                PlanAction::RelationRemove { relation } => {
                    rels += 1;
                    out.push_str(&format!(
                        "  - relation {} {} {}\n",
                        relation.from, relation.kind, relation.to
                    ));
                }
            }
        }
        out.push_str(&format!(
            "\nPlan: {creates} to create, {updates} to update, {heals} to heal, {destroys} to destroy, {rels} relation changes.\n"
        ));
        out
    }
}

/// Load a declarative fleet spec from `.toml` or `.yaml`/`.yml`.
pub fn load_fleet_file(path: &Path) -> Result<FleetSpec> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read fleet manifest {}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut spec = match ext.as_str() {
        "yaml" | "yml" => parse_yaml_fleet(&raw)
            .with_context(|| format!("failed to parse YAML fleet manifest {}", path.display()))?,
        _ => toml::from_str::<FleetSpec>(&raw)
            .with_context(|| format!("failed to parse TOML fleet manifest {}", path.display()))?,
    };
    if spec.name.is_none() {
        spec.name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .or_else(|| Some("default".to_owned()));
    }
    Ok(spec)
}

/// Parse a FleetSpec directly from a TOML string.
pub fn parse_toml_fleet(text: &str) -> Result<FleetSpec> {
    toml::from_str::<FleetSpec>(text).context("invalid TOML fleet manifest")
}

/// Lightweight YAML subset parser for `h1.yaml` manifests (supports nested maps, lists of maps,
/// inline arrays `[a, b]`, strings, numbers, booleans, comments) -> deserializes via `serde_json`.
pub fn parse_yaml_fleet(text: &str) -> Result<FleetSpec> {
    let value = yaml_to_json(text)?;
    serde_json::from_value(value).context("invalid YAML fleet structure")
}

fn yaml_scalar(raw: &str) -> Value {
    let s = raw.trim();
    if s.is_empty() || s == "null" || s == "~" {
        return Value::Null;
    }
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        return Value::String(s[1..s.len() - 1].to_owned());
    }
    if s == "true" {
        return Value::Bool(true);
    }
    if s == "false" {
        return Value::Bool(false);
    }
    if let Ok(i) = s.parse::<i64>() {
        return Value::Number(i.into());
    }
    if let Ok(f) = s.parse::<f64>()
        && let Some(n) = serde_json::Number::from_f64(f)
    {
        return Value::Number(n);
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Value::Array(Vec::new());
        }
        let items = inner.split(',').map(yaml_scalar).collect();
        return Value::Array(items);
    }
    Value::String(s.to_owned())
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn yaml_to_json(text: &str) -> Result<Value> {
    let lines: Vec<(usize, String)> = text
        .lines()
        .filter_map(|raw| {
            let cleaned = strip_yaml_comment(raw).trim_end();
            if cleaned.trim().is_empty() {
                None
            } else {
                let indent = cleaned.chars().take_while(|c| *c == ' ').count();
                Some((indent, cleaned[indent..].to_owned()))
            }
        })
        .collect();
    let mut idx = 0usize;
    parse_yaml_block(&lines, &mut idx, 0)
}

fn parse_yaml_block(
    lines: &[(usize, String)],
    idx: &mut usize,
    min_indent: usize,
) -> Result<Value> {
    if *idx >= lines.len() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    if lines[*idx].1.starts_with("- ") || lines[*idx].1 == "-" {
        let mut arr = Vec::new();
        let list_indent = lines[*idx].0;
        while *idx < lines.len() && lines[*idx].0 == list_indent {
            let content = &lines[*idx].1;
            let Some(rest) = content
                .strip_prefix("- ")
                .or_else(|| (content == "-").then_some(""))
            else {
                break;
            };
            let rest = rest.trim().to_owned();
            *idx += 1;
            if rest.is_empty() {
                if *idx < lines.len() && lines[*idx].0 > list_indent {
                    arr.push(parse_yaml_block(lines, idx, lines[*idx].0)?);
                } else {
                    arr.push(Value::Null);
                }
            } else if let Some((k, v)) = rest.split_once(':') {
                let mut map = serde_json::Map::new();
                let key = k.trim().to_owned();
                let v_trim = v.trim();
                if v_trim.is_empty() && *idx < lines.len() && lines[*idx].0 > list_indent + 2 {
                    map.insert(key, parse_yaml_block(lines, idx, lines[*idx].0)?);
                } else {
                    map.insert(key, yaml_scalar(v_trim));
                }
                while *idx < lines.len() && lines[*idx].0 > list_indent {
                    let sub_indent = lines[*idx].0;
                    if let Value::Object(sub_map) = parse_yaml_block(lines, idx, sub_indent)? {
                        for (sk, sv) in sub_map {
                            map.insert(sk, sv);
                        }
                    } else {
                        break;
                    }
                }
                arr.push(Value::Object(map));
            } else {
                arr.push(yaml_scalar(&rest));
            }
        }
        return Ok(Value::Array(arr));
    }

    let mut map = serde_json::Map::new();
    while *idx < lines.len() && lines[*idx].0 >= min_indent {
        let cur_indent = lines[*idx].0;
        if cur_indent != min_indent {
            break;
        }
        let line = lines[*idx].1.clone();
        let Some((k, v)) = line.split_once(':') else {
            anyhow::bail!("unexpected YAML line: {line:?}");
        };
        let key = k.trim().trim_matches('"').trim_matches('\'').to_owned();
        let v_trim = v.trim();
        *idx += 1;
        if v_trim.is_empty() {
            if *idx < lines.len() && lines[*idx].0 > cur_indent {
                let child_indent = lines[*idx].0;
                map.insert(key, parse_yaml_block(lines, idx, child_indent)?);
            } else {
                map.insert(key, Value::Object(serde_json::Map::new()));
            }
        } else {
            map.insert(key, yaml_scalar(v_trim));
        }
    }
    Ok(Value::Object(map))
}

fn valid_agent_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Validate the fleet spec and its relation DAG for cycles, returning topological
/// startup and reverse teardown orders.
pub fn validate_and_order(spec: &FleetSpec) -> Result<ValidatedFleet> {
    const VALID_KINDS: &[&str] = &["agy", "claude", "codex", "pi", "opencode", "droid", "cmd"];
    const VALID_RESTART: &[&str] = &["never", "on_failure", "always"];
    const VALID_BREACH: &[&str] = &["nudge", "renew", "failover", "stop"];
    const VALID_REL: &[&str] = &["parent", "supervises", "depends_on", "pairs_with"];

    if let Some(g) = &spec.guards {
        validate_guard(g, "guards", VALID_BREACH)?;
    }

    for (name, agent) in &spec.agents {
        if !valid_agent_name(name) {
            anyhow::bail!("invalid agent name {name:?}");
        }
        if agent.node != "local" && !spec.nodes.contains_key(&agent.node) {
            anyhow::bail!(
                "agent {name:?} references undeclared node {:?} (declare [nodes.{}] or use \"local\")",
                agent.node,
                agent.node
            );
        }
        if !VALID_KINDS.contains(&agent.kind.as_str()) {
            anyhow::bail!(
                "agent {name:?} has unknown kind {:?} (expected one of: {})",
                agent.kind,
                VALID_KINDS.join(", ")
            );
        }
        if agent.kind == "cmd" && agent.command.is_empty() {
            anyhow::bail!("agent {name:?} has kind = \"cmd\" but no `command` array");
        }
        if !VALID_RESTART.contains(&agent.restart_policy.as_str()) {
            anyhow::bail!(
                "agent {name:?} has invalid restart_policy {:?} (expected never | on_failure | always)",
                agent.restart_policy
            );
        }
        if let Some(g) = &agent.guard {
            validate_guard(g, &format!("agents.{name}.guard"), VALID_BREACH)?;
        }
    }

    // Build directed startup prerequisite graph: edge `prereq -> dependent`.
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
    for name in spec.agents.keys() {
        adj.insert(name.clone(), BTreeSet::new());
        indegree.insert(name.clone(), 0);
    }

    for rel in &spec.relations {
        if !spec.agents.contains_key(&rel.from) {
            anyhow::bail!("relation references unknown agent {:?}", rel.from);
        }
        if !spec.agents.contains_key(&rel.to) {
            anyhow::bail!("relation references unknown agent {:?}", rel.to);
        }
        if rel.from == rel.to {
            anyhow::bail!("relation cannot point agent {:?} to itself", rel.from);
        }
        if !VALID_REL.contains(&rel.kind.as_str()) {
            anyhow::bail!(
                "unknown relation kind {:?} (expected parent | supervises | depends_on | pairs_with)",
                rel.kind
            );
        }
        // `a depends_on b` => b must start before a (`b -> a`).
        // `a parent b` or `a supervises b` => a starts before b (`a -> b`).
        let directed = match rel.kind.as_str() {
            "depends_on" => Some((&rel.to, &rel.from)),
            "parent" | "supervises" => Some((&rel.from, &rel.to)),
            "pairs_with" => None,
            _ => None,
        };
        if let Some((prereq, dep)) = directed
            && adj.get_mut(prereq).unwrap().insert(dep.clone())
        {
            *indegree.get_mut(dep).unwrap() += 1;
        }
    }

    // Kahn's algorithm (deterministic alphabetical tie-breaking via BTreeSet).
    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(name, _)| name.clone())
        .collect();
    let mut startup_order = Vec::with_capacity(spec.agents.len());
    while let Some(next) = ready.pop_first() {
        startup_order.push(next.clone());
        if let Some(children) = adj.get(&next) {
            for child in children {
                let deg = indegree.get_mut(child).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    ready.insert(child.clone());
                }
            }
        }
    }

    if startup_order.len() != spec.agents.len() {
        let cyclic: Vec<String> = indegree
            .into_iter()
            .filter(|(_, deg)| *deg > 0)
            .map(|(n, _)| n)
            .collect();
        // Find a concrete cycle trace for an actionable error message.
        let trace = find_cycle_trace(&adj, &cyclic);
        anyhow::bail!(
            "relation DAG contains a cycle: {} (fix relations before `h1 apply`)",
            trace.join(" -> ")
        );
    }

    let mut teardown_order = startup_order.clone();
    teardown_order.reverse();
    Ok(ValidatedFleet {
        startup_order,
        teardown_order,
    })
}

fn find_cycle_trace(adj: &BTreeMap<String, BTreeSet<String>>, cyclic: &[String]) -> Vec<String> {
    let cyclic_set: BTreeSet<&str> = cyclic.iter().map(String::as_str).collect();
    let Some(start) = cyclic.first() else {
        return Vec::new();
    };
    let mut q = VecDeque::new();
    q.push_back(vec![start.clone()]);
    while let Some(path) = q.pop_front() {
        let last = path.last().unwrap();
        if let Some(nexts) = adj.get(last) {
            for nxt in nexts {
                if !cyclic_set.contains(nxt.as_str()) {
                    continue;
                }
                if let Some(pos) = path.iter().position(|p| p == nxt) {
                    let mut cycle = path[pos..].to_vec();
                    cycle.push(nxt.clone());
                    return cycle;
                }
                let mut extended = path.clone();
                extended.push(nxt.clone());
                q.push_back(extended);
            }
        }
    }
    cyclic.to_vec()
}

fn validate_guard(g: &GuardSpec, where_at: &str, valid_breach: &[&str]) -> Result<()> {
    if let Some(s) = &g.stall_limit {
        parse_duration_ms(s).with_context(|| format!("{where_at}.stall_limit"))?;
    }
    if let Some(s) = &g.spin_limit {
        parse_duration_ms(s).with_context(|| format!("{where_at}.spin_limit"))?;
    }
    if let Some(s) = &g.zero_diff_limit {
        parse_duration_ms(s).with_context(|| format!("{where_at}.zero_diff_limit"))?;
    }
    if let Some(b) = &g.on_breach
        && !valid_breach.contains(&b.as_str())
    {
        anyhow::bail!(
            "{where_at}.on_breach has invalid value {b:?} (expected nudge | renew | failover | stop)"
        );
    }
    Ok(())
}

/// Resolve effective guard policy for an agent (agent override merged with fleet default).
pub fn effective_guard(spec: &FleetSpec, agent: &AgentSpec) -> Option<GuardSpec> {
    match (&spec.guards, &agent.guard) {
        (None, None) => None,
        (Some(base), None) => Some(base.clone()),
        (None, Some(ov)) => Some(ov.clone()),
        (Some(base), Some(ov)) => Some(GuardSpec {
            stall_limit: ov.stall_limit.clone().or_else(|| base.stall_limit.clone()),
            spin_limit: ov.spin_limit.clone().or_else(|| base.spin_limit.clone()),
            soft_ctx_pct: ov.soft_ctx_pct.or(base.soft_ctx_pct),
            max_ctx_pct: ov.max_ctx_pct.or(base.max_ctx_pct),
            zero_diff_limit: ov
                .zero_diff_limit
                .clone()
                .or_else(|| base.zero_diff_limit.clone()),
            max_restarts: ov.max_restarts.or(base.max_restarts),
            on_breach: ov.on_breach.clone().or_else(|| base.on_breach.clone()),
            nudge_text: ov.nudge_text.clone().or_else(|| base.nudge_text.clone()),
        }),
    }
}

/// Compute a deterministic Terraform-style diff & drift report comparing `desired` vs `live`
/// (and previously `managed` fleet state for `- destroy` detection).
pub fn compute_plan(
    desired: &FleetSpec,
    live: &LiveFleet,
    managed: Option<&FleetStateFile>,
) -> Result<FleetPlan> {
    let validated = validate_and_order(desired)?;
    let mut actions = Vec::new();
    let mut drifts = Vec::new();

    for name in &validated.startup_order {
        let agent = &desired.agents[name];
        let eff_guard = effective_guard(desired, agent);
        match live.agents.get(name) {
            None => {
                let was_managed = managed.is_some_and(|m| m.agents.contains_key(name));
                if was_managed {
                    actions.push(PlanAction::Heal {
                        name: name.clone(),
                        node: agent.node.clone(),
                        reason: "managed session missing (crashed/stopped)".to_owned(),
                    });
                    drifts.push(DriftItem {
                        target: name.clone(),
                        node: agent.node.clone(),
                        kind: "crashed".to_owned(),
                        detail: "managed session is not running".to_owned(),
                    });
                } else {
                    actions.push(PlanAction::Create {
                        name: name.clone(),
                        node: agent.node.clone(),
                        kind: agent.kind.clone(),
                        model: agent.model.clone(),
                    });
                    drifts.push(DriftItem {
                        target: name.clone(),
                        node: agent.node.clone(),
                        kind: "missing".to_owned(),
                        detail: "desired session is not running".to_owned(),
                    });
                }
            }
            Some(actual) => {
                if !actual.running || matches!(actual.state.as_str(), "dead" | "gone") {
                    actions.push(PlanAction::Heal {
                        name: name.clone(),
                        node: agent.node.clone(),
                        reason: format!("session state is {}", actual.state),
                    });
                    drifts.push(DriftItem {
                        target: name.clone(),
                        node: agent.node.clone(),
                        kind: "crashed".to_owned(),
                        detail: format!("session state is {}", actual.state),
                    });
                    continue;
                }
                if actual.state == "stalled" && agent.restart_policy != "never" {
                    actions.push(PlanAction::Heal {
                        name: name.clone(),
                        node: agent.node.clone(),
                        reason: "session is stalled".to_owned(),
                    });
                    drifts.push(DriftItem {
                        target: name.clone(),
                        node: agent.node.clone(),
                        kind: "stalled".to_owned(),
                        detail: "session quiet past stall threshold".to_owned(),
                    });
                    continue;
                }
                if let (Some(pct), Some(max_ctx)) = (
                    actual.ctx_pct,
                    eff_guard.as_ref().and_then(|g| g.max_ctx_pct),
                ) && pct >= max_ctx
                {
                    actions.push(PlanAction::Heal {
                        name: name.clone(),
                        node: agent.node.clone(),
                        reason: format!("ctx {pct:.1}% >= max_ctx_pct {max_ctx:.1}%"),
                    });
                    drifts.push(DriftItem {
                        target: name.clone(),
                        node: agent.node.clone(),
                        kind: "ctx_high".to_owned(),
                        detail: format!("ctx {pct:.1}% breached ceiling {max_ctx:.1}%"),
                    });
                    continue;
                }
                let mut update_reasons = Vec::new();
                if let Some(want_cwd) = &agent.cwd
                    && actual.cwd.as_deref() != Some(want_cwd.as_str())
                {
                    update_reasons.push(format!(
                        "cwd {:?} -> {:?}",
                        actual.cwd.as_deref().unwrap_or("-"),
                        want_cwd
                    ));
                    drifts.push(DriftItem {
                        target: name.clone(),
                        node: agent.node.clone(),
                        kind: "wrong_cwd".to_owned(),
                        detail: format!(
                            "live cwd {:?} != desired {:?}",
                            actual.cwd.as_deref().unwrap_or("-"),
                            want_cwd
                        ),
                    });
                }
                if let Some(want_model) = &agent.model
                    && actual.model.as_deref() != Some(want_model.as_str())
                {
                    update_reasons.push(format!(
                        "model {:?} -> {:?}",
                        actual.model.as_deref().unwrap_or("-"),
                        want_model
                    ));
                    drifts.push(DriftItem {
                        target: name.clone(),
                        node: agent.node.clone(),
                        kind: "wrong_model".to_owned(),
                        detail: format!(
                            "live model {:?} != desired {:?}",
                            actual.model.as_deref().unwrap_or("-"),
                            want_model
                        ),
                    });
                }
                if !update_reasons.is_empty() {
                    actions.push(PlanAction::Update {
                        name: name.clone(),
                        node: agent.node.clone(),
                        reasons: update_reasons,
                    });
                }
            }
        }
    }

    // Previously managed agents removed from the manifest -> `- destroy`.
    if let Some(prev) = managed {
        for (old_name, old_agent) in &prev.agents {
            if !desired.agents.contains_key(old_name) {
                actions.push(PlanAction::Destroy {
                    name: old_name.clone(),
                    node: old_agent.node.clone(),
                    reason: "removed from fleet manifest".to_owned(),
                });
                drifts.push(DriftItem {
                    target: old_name.clone(),
                    node: old_agent.node.clone(),
                    kind: "orphan".to_owned(),
                    detail: "managed session removed from manifest".to_owned(),
                });
            }
        }
    }

    // Reconcile relations.
    let desired_rels: BTreeSet<RelationSpec> = desired.relations.iter().cloned().collect();
    for rel in &desired_rels {
        if !live.relations.contains(rel) {
            actions.push(PlanAction::RelationAdd {
                relation: rel.clone(),
            });
            drifts.push(DriftItem {
                target: format!("{}->{}", rel.from, rel.to),
                node: desired
                    .agents
                    .get(&rel.from)
                    .map(|a| a.node.clone())
                    .unwrap_or_else(|| "local".to_owned()),
                kind: "missing_relation".to_owned(),
                detail: format!("relation `{} {} {}` not live", rel.from, rel.kind, rel.to),
            });
        }
    }
    if let Some(prev) = managed {
        for old_rel in &prev.relations {
            if !desired_rels.contains(old_rel) && live.relations.contains(old_rel) {
                actions.push(PlanAction::RelationRemove {
                    relation: old_rel.clone(),
                });
            }
        }
    }

    Ok(FleetPlan {
        fleet_name: desired.name.clone().unwrap_or_else(|| "default".to_owned()),
        startup_order: validated.startup_order,
        teardown_order: validated.teardown_order,
        actions,
        drifts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TOML: &str = r#"
name = "beta-fleet"

[nodes.local]
transport = "local"

[nodes.omarchy]
transport = "ssh"
host = "omarchy"

[guards]
stall_limit = "30m"
max_ctx_pct = 75
soft_ctx_pct = 60
on_breach = "failover"

[agents.lead]
node = "local"
kind = "cmd"
command = ["cat"]
role = "commander"
model = "gemini-4-neon"

[agents.worker-a]
node = "local"
kind = "cmd"
command = ["cat"]
role = "worker"

[agents.worker-b]
node = "omarchy"
kind = "cmd"
command = ["cat"]
role = "worker"

[[relations]]
from = "lead"
kind = "supervises"
to = "worker-a"

[[relations]]
from = "worker-b"
kind = "depends_on"
to = "worker-a"
"#;

    #[test]
    fn toml_and_yaml_parse_dag_order_and_cycle_rejection() {
        let spec = parse_toml_fleet(SAMPLE_TOML).unwrap();
        let validated = validate_and_order(&spec).unwrap();
        // lead supervises worker-a => lead before worker-a; worker-b depends_on worker-a => worker-a before worker-b.
        assert_eq!(
            validated.startup_order,
            vec!["lead", "worker-a", "worker-b"]
        );
        assert_eq!(
            validated.teardown_order,
            vec!["worker-b", "worker-a", "lead"]
        );

        let cyclic_toml = r#"
[agents.a]
kind = "cmd"
command = ["cat"]
[agents.b]
kind = "cmd"
command = ["cat"]
[[relations]]
from = "a"
kind = "depends_on"
to = "b"
[[relations]]
from = "b"
kind = "depends_on"
to = "a"
"#;
        let cyclic = parse_toml_fleet(cyclic_toml).unwrap();
        let err = validate_and_order(&cyclic).unwrap_err().to_string();
        assert!(err.contains("cycle"), "{err}");

        let yaml = r#"
name: yaml-fleet
agents:
  lead:
    kind: cmd
    command: ["cat"]
    role: commander
  worker:
    kind: cmd
    command: ["cat"]
relations:
  - from: lead
    kind: supervises
    to: worker
"#;
        let yspec = parse_yaml_fleet(yaml).unwrap();
        assert_eq!(yspec.name.as_deref(), Some("yaml-fleet"));
        let yord = validate_and_order(&yspec).unwrap();
        assert_eq!(yord.startup_order, vec!["lead", "worker"]);
    }

    #[test]
    fn diff_detects_create_heal_update_destroy_and_idempotent_noop() {
        let spec = parse_toml_fleet(SAMPLE_TOML).unwrap();
        // Cold start: 3 creates + 2 relation adds.
        let cold = compute_plan(&spec, &LiveFleet::default(), None).unwrap();
        assert!(!cold.is_noop());
        assert_eq!(cold.actions.len(), 5);

        // Fully converged: 0 actions, 0 drift.
        let mut live = LiveFleet::default();
        for (name, node, model) in [
            ("lead", "local", Some("gemini-4-neon")),
            ("worker-a", "local", None),
            ("worker-b", "omarchy", None),
        ] {
            live.agents.insert(
                name.into(),
                LiveAgent {
                    name: name.into(),
                    node: node.into(),
                    state: "working".into(),
                    running: true,
                    cwd: None,
                    model: model.map(str::to_owned),
                    ctx_pct: Some(30.0),
                    command: vec!["cat".into()],
                },
            );
        }
        for rel in &spec.relations {
            live.relations.insert(rel.clone());
        }
        let converged = compute_plan(&spec, &live, None).unwrap();
        assert!(
            converged.is_noop(),
            "expected noop: {:?}",
            converged.actions
        );
        assert!(!converged.has_drift());

        // Simulate worker-a crash + managed state -> heals ONLY worker-a.
        live.agents.remove("worker-a");
        let mut managed = FleetStateFile::default();
        managed.agents.insert(
            "worker-a".into(),
            ManagedAgentState {
                name: "worker-a".into(),
                node: "local".into(),
                kind: "cmd".into(),
                model: None,
                cwd: None,
                ports: vec![],
            },
        );
        let drifted = compute_plan(&spec, &live, Some(&managed)).unwrap();
        assert!(drifted.has_drift());
        assert!(matches!(
            &drifted.actions[0],
            PlanAction::Heal { name, .. } if name == "worker-a"
        ));
    }
}
