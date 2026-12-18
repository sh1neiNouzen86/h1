//! Terraform-style declarative fleet reconciliation (`h1 plan`, `h1 apply`, `h1 drift`, `h1 destroy`).
//!
//! Uses `battleplan::fleet` for manifest loading, DAG cycle validation, and deterministic diffing,
//! `h1_store::StateLock` for atomic mutual exclusion (`0600`), and supports both local and remote
//! (`ssh` / `bourbon`) nodes transparently.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;

use ::battleplan::fleet::{
    self, AgentSpec, FleetSpec, FleetStateFile, LiveAgent, LiveFleet, ManagedAgentState, NodeSpec,
    PlanAction, RelationSpec,
};
use h1_store::StateLock;

use super::*;

#[derive(Debug, Args)]
pub(crate) struct ApplyArgs {
    /// Declarative fleet manifest path (defaults to `h1.toml`, else `h1.yaml`).
    #[arg(short = 'f', long = "file", value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// Skip interactive confirmation prompt.
    #[arg(long = "auto-approve", short = 'y')]
    pub auto_approve: bool,
    /// Print JSON summary instead of human progress lines.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct DriftArgs {
    /// Declarative fleet manifest path (defaults to `h1.toml`, else `h1.yaml`).
    #[arg(short = 'f', long = "file", value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// Print JSON drift report instead of text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct DestroyArgs {
    /// Declarative fleet manifest path (defaults to `h1.toml`, else `h1.yaml`).
    #[arg(short = 'f', long = "file", value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// Skip interactive confirmation prompt.
    #[arg(long = "auto-approve", short = 'y')]
    pub auto_approve: bool,
    /// Force-kill managed sessions without waiting for graceful exit.
    #[arg(long)]
    pub force: bool,
    /// Print JSON summary instead of text.
    #[arg(long)]
    pub json: bool,
}

/// True when `h1 plan` should route to the declarative fleet engine instead of legacy `.bp`.
pub(crate) fn is_fleet_plan(args: &::battleplan::cli::PlanArgs) -> bool {
    if args.manifest.is_some() {
        return true;
    }
    match &args.file {
        None => true,
        Some(path) => matches!(
            path.extension()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("toml" | "yaml" | "yml")
        ),
    }
}

fn resolve_manifest(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    let toml_path = PathBuf::from("h1.toml");
    if toml_path.is_file() {
        return Ok(toml_path);
    }
    let yaml_path = PathBuf::from("h1.yaml");
    if yaml_path.is_file() {
        return Ok(yaml_path);
    }
    let yml_path = PathBuf::from("h1.yml");
    if yml_path.is_file() {
        return Ok(yml_path);
    }
    Err(anyhow!(
        "no fleet manifest found (create `h1.toml` / `h1.yaml` or pass `-f PATH`)"
    ))
}

fn state_file_path(fleet_name: &str) -> PathBuf {
    let safe: String = fleet_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    session::session_dir().join(format!("fleet-{safe}.state.json"))
}

fn state_lock_path(fleet_name: &str) -> PathBuf {
    let safe: String = fleet_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    session::session_dir().join(format!("fleet-{safe}.state.lock"))
}

fn read_state(path: &Path) -> Option<FleetStateFile> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_state_atomic(path: &Path, state: &FleetStateFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(state)?;
    fs::write(&tmp, &data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

fn fleet_run_id(fleet_name: &str) -> String {
    format!("fleet-{fleet_name}")
}

/// Resolve the command argv to launch an agent of `spec.kind`.
fn agent_command(agent: &AgentSpec) -> Result<Vec<String>> {
    if !agent.command.is_empty() {
        return Ok(agent.command.clone());
    }
    let prog = match agent.kind.as_str() {
        "agy" => "agy",
        "claude" => "claude",
        "codex" => "codex",
        "pi" => "pi",
        "opencode" => "opencode",
        "droid" => "droid",
        other => anyhow::bail!("agent kind {other:?} requires an explicit `command = [...]`"),
    };
    Ok(vec![prog.to_owned()])
}

/// Resolve a node's spec (defaulting `"local"` to local transport).
fn node_spec_for(spec: &FleetSpec, node_name: &str) -> NodeSpec {
    spec.nodes
        .get(node_name)
        .cloned()
        .unwrap_or_else(|| NodeSpec {
            transport: if node_name == "local" {
                "local".to_owned()
            } else {
                "ssh".to_owned()
            },
            host: (node_name != "local").then(|| node_name.to_owned()),
            user: None,
            port: None,
            h1_bin: None,
            url: None,
            token_env: None,
        })
}

fn is_local_node(node: &NodeSpec) -> bool {
    node.transport == "local"
}

fn shell_quote_arg(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '=' | '@' | '+')
        })
    {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Execute `h1 <args...>` on a remote node (`ssh` or `bourbon`), returning stdout.
pub(crate) fn exec_on_node(node: &NodeSpec, args: &[String]) -> Result<String> {
    match node.transport.as_str() {
        "ssh" => {
            let host = node
                .host
                .as_deref()
                .ok_or_else(|| anyhow!("ssh node missing `host`"))?;
            let target = match &node.user {
                Some(u) => format!("{u}@{host}"),
                None => host.to_owned(),
            };
            let remote_bin = node.h1_bin.as_deref().unwrap_or("h1");
            // Ensure `~/.local/bin` and `~/.cargo/bin` are on PATH for non-interactive SSH shells.
            let quoted_args: Vec<String> = args.iter().map(|a| shell_quote_arg(a)).collect();
            let remote_cmd = format!(
                "PATH=\"$HOME/.local/bin:$HOME/.cargo/bin:$PATH\" {} {}",
                shell_quote_arg(remote_bin),
                quoted_args.join(" ")
            );
            let mut cmd = Command::new("ssh");
            cmd.args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ControlMaster=auto",
                "-o",
                "ControlPersist=5m",
            ]);
            if let Some(port) = node.port {
                cmd.args(["-p", &port.to_string()]);
            }
            cmd.arg(&target)
                .arg(remote_cmd)
                .stdin(std::process::Stdio::null());
            let out = cmd
                .output()
                .with_context(|| format!("failed to run ssh against {target}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                let detail = if !stderr.is_empty() { stderr } else { stdout };
                anyhow::bail!("remote h1 on {target} failed: {detail}");
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        "bourbon" => {
            let host = node.host.as_deref().unwrap_or("bourbon");
            let remote_bin = node.h1_bin.as_deref().unwrap_or("h1");
            let mut cmd = Command::new("bourbon");
            let sub = if host == "omarchy" { "vm" } else { "host" };
            cmd.args(["--yes", sub, "exec", "--", remote_bin])
                .args(args)
                .stdin(std::process::Stdio::null());
            let out = cmd
                .output()
                .with_context(|| format!("failed to run bourbon RPC against {host}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                anyhow::bail!("bourbon remote h1 ({host}) failed: {stderr}");
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        other => anyhow::bail!("unsupported node transport {other:?}"),
    }
}

/// Observe live sessions and relations across all nodes referenced by `spec` (and `managed`).
fn observe_live_fleet(spec: &FleetSpec, managed: Option<&FleetStateFile>) -> LiveFleet {
    let mut node_names: BTreeSet<String> = BTreeSet::new();
    for agent in spec.agents.values() {
        node_names.insert(agent.node.clone());
    }
    if let Some(m) = managed {
        for a in m.agents.values() {
            node_names.insert(a.node.clone());
        }
    }

    let mut live = LiveFleet::default();
    for node_name in node_names {
        let node = node_spec_for(spec, &node_name);
        if is_local_node(&node) {
            observe_local_node(&node_name, &mut live);
        } else {
            observe_remote_node(&node_name, &node, &mut live);
        }
    }
    // Include previously recorded cross-node relations that remain valid (both endpoints live).
    if let Some(m) = managed {
        for rel in &m.relations {
            let from_node = spec.agents.get(&rel.from).map(|a| a.node.as_str());
            let to_node = spec.agents.get(&rel.to).map(|a| a.node.as_str());
            if from_node != to_node
                && live.agents.get(&rel.from).is_some_and(|a| a.running)
                && live.agents.get(&rel.to).is_some_and(|a| a.running)
            {
                live.relations.insert(rel.clone());
            }
        }
    }
    live
}

fn observe_local_node(node_name: &str, live: &mut LiveFleet) {
    let timeout = Duration::from_millis(800);
    for entry in session::entries() {
        let socket = PathBuf::from(&entry.socket);
        let status = commands::request_with_timeout(&socket, json!({ "op": "status" }), timeout);
        let screen = commands::request_with_timeout(&socket, json!({ "op": "screen" }), timeout)
            .ok()
            .and_then(|v| v.get("screen").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        match status {
            Ok(st) => {
                let running = st.get("running").and_then(Value::as_bool).unwrap_or(true);
                let quiet_ms = st.get("quiet_ms").and_then(Value::as_u64).unwrap_or(0);
                let state = if !running {
                    "gone".to_owned()
                } else {
                    state::classify(&screen, quiet_ms, 8000).name().to_owned()
                };
                let ctx_pct = st
                    .get("ctx_pct")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .or_else(|| state::extract_ctx_pct(&screen));
                live.agents.insert(
                    entry.name.clone(),
                    LiveAgent {
                        name: entry.name.clone(),
                        node: node_name.to_owned(),
                        state,
                        running,
                        cwd: entry.cwd.clone(),
                        model: entry.model.clone(),
                        ctx_pct,
                        command: entry.command.clone(),
                    },
                );
            }
            Err(_) => {
                live.agents.insert(
                    entry.name.clone(),
                    LiveAgent {
                        name: entry.name.clone(),
                        node: node_name.to_owned(),
                        state: "dead".to_owned(),
                        running: false,
                        cwd: entry.cwd.clone(),
                        model: entry.model.clone(),
                        ctx_pct: None,
                        command: entry.command.clone(),
                    },
                );
            }
        }
    }
    let (edges, _) = relations::all_edges();
    for edge in edges {
        let kind = match edge.kind {
            crate::wire::RelationKind::Parent => "parent",
            crate::wire::RelationKind::Supervises => "supervises",
            crate::wire::RelationKind::DependsOn => "depends_on",
            crate::wire::RelationKind::PairsWith => "pairs_with",
        };
        live.relations.insert(RelationSpec {
            from: edge.from,
            kind: kind.to_owned(),
            to: edge.to,
            cascade: edge.cascade,
        });
    }
}

fn observe_remote_node(node_name: &str, node: &NodeSpec, live: &mut LiveFleet) {
    if let Ok(list_raw) = exec_on_node(node, &["list".into(), "--json".into()])
        && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(list_raw.trim())
    {
        for item in items {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let state = item
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("working")
                .to_owned();
            let running = !matches!(state.as_str(), "dead" | "gone");
            let cwd = item.get("cwd").and_then(Value::as_str).map(str::to_owned);
            let model = item.get("model").and_then(Value::as_str).map(str::to_owned);
            let command = item
                .get("command")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            live.agents.insert(
                name.to_owned(),
                LiveAgent {
                    name: name.to_owned(),
                    node: node_name.to_owned(),
                    state,
                    running,
                    cwd,
                    model,
                    ctx_pct: None,
                    command,
                },
            );
        }
    }
    if let Ok(rel_raw) = exec_on_node(node, &["relation".into(), "list".into(), "--json".into()])
        && let Ok(Value::Array(edges)) = serde_json::from_str::<Value>(rel_raw.trim())
    {
        for e in edges {
            if let (Some(from), Some(kind), Some(to)) = (
                e.get("from").and_then(Value::as_str),
                e.get("kind").and_then(Value::as_str),
                e.get("to").and_then(Value::as_str),
            ) {
                live.relations.insert(RelationSpec {
                    from: from.to_owned(),
                    kind: kind.to_owned(),
                    to: to.to_owned(),
                    cascade: e.get("cascade").and_then(Value::as_bool).unwrap_or(false),
                });
            }
        }
    }
}

/// `h1 plan [-f h1.toml] [--json]`
pub(crate) fn plan(args: &::battleplan::cli::PlanArgs) -> Result<i32> {
    let manifest_path = resolve_manifest(args.manifest.as_deref().or(args.file.as_deref()))?;
    let spec = fleet::load_fleet_file(&manifest_path)?;
    let fleet_name = spec.name.clone().unwrap_or_else(|| "default".to_owned());
    let managed = read_state(&state_file_path(&fleet_name));
    let live = observe_live_fleet(&spec, managed.as_ref());
    let plan = fleet::compute_plan(&spec, &live, managed.as_ref())?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
    } else {
        print!("{}", plan.render_text());
    }
    Ok(0)
}

/// `h1 drift [-f h1.toml] [--json]` — exits 0 if converged, 1 with exact drift report if drifted.
pub(crate) fn drift(args: DriftArgs) -> Result<i32> {
    let manifest_path = resolve_manifest(args.file.as_deref())?;
    let spec = fleet::load_fleet_file(&manifest_path)?;
    let fleet_name = spec.name.clone().unwrap_or_else(|| "default".to_owned());
    let managed = read_state(&state_file_path(&fleet_name));
    let live = observe_live_fleet(&spec, managed.as_ref());
    let plan = fleet::compute_plan(&spec, &live, managed.as_ref())?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "fleet": plan.fleet_name,
                "drifted": plan.has_drift(),
                "drifts": plan.drifts,
            }))?
        );
    } else if !plan.has_drift() {
        println!("No drift detected for fleet {:?}.", plan.fleet_name);
    } else {
        println!(
            "Drift detected for fleet {:?} ({} finding(s)):",
            plan.fleet_name,
            plan.drifts.len()
        );
        for d in &plan.drifts {
            println!(
                "  ! [{}] {} (node={}): {}",
                d.kind, d.target, d.node, d.detail
            );
        }
    }
    Ok(if plan.has_drift() { 1 } else { 0 })
}

fn confirm_action(prompt: &str, auto_approve: bool) -> Result<bool> {
    if auto_approve || !io::stdin().is_terminal() {
        return Ok(true);
    }
    eprint!("{prompt} [y/N]: ");
    let _ = io::stderr().flush();
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Claim declared ports via `h1` resources transaction (only for local node).
fn claim_ports(run_id: &str, ports: &[u16]) -> Result<()> {
    if ports.is_empty() {
        return Ok(());
    }
    let dir = session::session_dir();
    let outcome = resources::transact(&dir, |items| {
        for &port in ports {
            if let Some(owner) = portcmd::claimed_by_other(items, port, run_id) {
                return Ok(Err(format!(
                    "port {port} is already claimed by run {owner}"
                )));
            }
            resources::claim(items, resources::Kind::Port, &port.to_string(), run_id);
        }
        Ok(Ok(()))
    })?;
    outcome.map_err(|msg| anyhow!(msg))
}

fn stop_agent_on_node(node: &NodeSpec, name: &str, force: bool, quiet: bool) -> Result<()> {
    if is_local_node(node) {
        if daemon::is_running() {
            let _ = commands::request_with_timeout(
                &session::daemon_socket(),
                json!({
                    "op": "session_stop",
                    "name": name,
                    "force": force,
                    "grace_ms": if force { 0 } else { 600 },
                }),
                Duration::from_secs(3),
            );
            session::forget(name);
            let _ = resources::release(&session::session_dir(), Some(name));
            return Ok(());
        }
        if quiet {
            if let Ok(exe) = env::current_exe() {
                let mut cmd = Command::new(exe);
                cmd.args(["stop", "-n", name]);
                if force {
                    cmd.arg("--force");
                }
                let _ = cmd
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            return Ok(());
        }
        let _ = commands::stop(StopArgs {
            connection: SocketArgs {
                socket: None,
                name: Some(name.to_owned()),
            },
            timeout: 3,
            force,
        });
        Ok(())
    } else {
        let mut args = vec!["stop".into(), "-n".into(), name.to_owned()];
        if force {
            args.push("--force".into());
        }
        let _ = exec_on_node(node, &args);
        Ok(())
    }
}

fn launch_agent_on_node(
    spec: &FleetSpec,
    node: &NodeSpec,
    name: &str,
    agent: &AgentSpec,
    run_id: &str,
    quiet: bool,
) -> Result<()> {
    let command = agent_command(agent)?;
    if is_local_node(node) {
        claim_ports(run_id, &agent.ports)?;
        let parent = spec
            .relations
            .iter()
            .find(|r| r.to == name && (r.kind == "parent" || r.kind == "supervises"))
            .map(|r| r.from.clone());
        let env_pairs: Vec<(String, String)> = agent
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let guard_cfg = fleet::effective_guard(spec, agent).map(|g| crate::wire::GuardConfig {
            stall_limit_ms: g
                .stall_limit
                .as_deref()
                .and_then(|s| fleet::parse_duration_ms(s).ok()),
            spin_limit_ms: g
                .spin_limit
                .as_deref()
                .and_then(|s| fleet::parse_duration_ms(s).ok()),
            soft_ctx_pct: g.soft_ctx_pct,
            max_ctx_pct: g.max_ctx_pct,
            zero_diff_limit_ms: g
                .zero_diff_limit
                .as_deref()
                .and_then(|s| fleet::parse_duration_ms(s).ok()),
            max_restarts: g.max_restarts,
            fallback_models: agent.fallback_models.clone(),
            on_breach: g.on_breach.unwrap_or_else(|| "nudge".to_owned()),
            nudge_text: g.nudge_text,
        });
        if daemon::is_running() {
            let req = daemon::OpenSessionRequest {
                name: name.to_owned(),
                command,
                cwd: agent.cwd.clone(),
                title: Some(format!("h1: {name}")),
                cols: agent.cols,
                rows: agent.rows,
                env: env_pairs,
                record: None,
                role: agent.role.clone(),
                parent,
                model: agent.model.clone(),
                brief: None,
                resume_log: None,
                new_cmd: None,
                ready_regex: None,
                auto_rearm: false,
                guard: guard_cfg,
            };
            daemon::open_session_via_daemon(&req)?;
        } else if quiet {
            let exe = env::current_exe().context("resolve h1 exe")?;
            let mut argv: Vec<String> = vec![
                "open".into(),
                "--detached".into(),
                "-n".into(),
                name.to_owned(),
                "-C".into(),
                agent.cols.to_string(),
                "-R".into(),
                agent.rows.to_string(),
            ];
            if let Some(cwd) = &agent.cwd {
                argv.extend(["--cwd".into(), cwd.clone()]);
            }
            if let Some(role) = &agent.role {
                argv.extend(["--role".into(), role.clone()]);
            }
            if let Some(parent) = &parent {
                argv.extend(["--parent".into(), parent.clone()]);
            }
            if let Some(model) = &agent.model {
                argv.extend(["--model".into(), model.clone()]);
            }
            for (k, v) in &env_pairs {
                argv.extend(["--env".into(), format!("{k}={v}")]);
            }
            argv.push("--".into());
            argv.extend(command);
            let out = Command::new(exe)
                .args(&argv)
                .stdin(std::process::Stdio::null())
                .output()?;
            if !out.status.success() {
                anyhow::bail!(
                    "failed to open {name}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            if let Some(cfg) = guard_cfg
                && let Ok(sock) = session::socket_for(name)
            {
                let req = serde_json::to_value(crate::wire::Request::GuardSet { config: cfg })?;
                let _ = commands::request_with_timeout(&sock, req, Duration::from_millis(1000));
            }
        } else {
            commands::open(OpenArgs {
                name: Some(name.to_owned()),
                title: Some(format!("h1: {name}")),
                cols: agent.cols,
                rows: agent.rows,
                cwd: agent.cwd.as_ref().map(PathBuf::from),
                env: env_pairs,
                record: None,
                detached: true,
                quick_edit: false,
                terminal: None,
                timeout: 20,
                json: false,
                graph: GraphArgs {
                    role: agent.role.clone(),
                    parent,
                    model: agent.model.clone(),
                },
                renew: RenewArgs::default(),
                command: command.iter().map(OsString::from).collect(),
            })?;
            if let Some(cfg) = guard_cfg
                && let Ok(sock) = session::socket_for(name)
            {
                let req = serde_json::to_value(crate::wire::Request::GuardSet { config: cfg })?;
                let _ = commands::request_with_timeout(&sock, req, Duration::from_millis(1000));
            }
        }
        // Deliver initial prompt via safe bracketed paste if configured.
        if let Some(prompt) = &agent.prompt {
            let _ = commands::send(SendArgs {
                lab_name: None,
                connection: SocketArgs {
                    socket: None,
                    name: Some(name.to_owned()),
                },
                text: prompt.clone(),
                file: None,
                stdin: false,
                from_clipboard: false,
                bracketed_paste: true,
                no_bracketed_paste: false,
                settle_ms: Some(100),
                typing: TypingArgs::default(),
                keys: vec![],
                enter: false,
                submit: true,
                no_submit: false,
                ctrl_c: false,
                ctrl_d: false,
            });
        }
        Ok(())
    } else {
        let mut args: Vec<String> = vec![
            "open".into(),
            "--detached".into(),
            "-n".into(),
            name.to_owned(),
            "-C".into(),
            agent.cols.to_string(),
            "-R".into(),
            agent.rows.to_string(),
        ];
        if let Some(cwd) = &agent.cwd {
            args.extend(["--cwd".into(), cwd.clone()]);
        }
        if let Some(role) = &agent.role {
            args.extend(["--role".into(), role.clone()]);
        }
        if let Some(model) = &agent.model {
            args.extend(["--model".into(), model.clone()]);
        }
        for (k, v) in &agent.env {
            args.extend(["--env".into(), format!("{k}={v}")]);
        }
        args.push("--".into());
        args.extend(command);
        exec_on_node(node, &args)?;
        if let Some(prompt) = &agent.prompt {
            let _ = exec_on_node(
                node,
                &[
                    "send".into(),
                    "-n".into(),
                    name.to_owned(),
                    "--bracketed-paste".into(),
                    "--submit".into(),
                    prompt.clone(),
                ],
            );
        }
        Ok(())
    }
}

/// `h1 apply [-f h1.toml] [--auto-approve] [--json]`
pub(crate) fn apply(args: ApplyArgs) -> Result<i32> {
    let manifest_path = resolve_manifest(args.file.as_deref())?;
    let spec = fleet::load_fleet_file(&manifest_path)?;
    let fleet_name = spec.name.clone().unwrap_or_else(|| "default".to_owned());
    let run_id = fleet_run_id(&fleet_name);

    // Acquire exclusive state lock via `h1-store`.
    let _lock = StateLock::acquire(
        state_lock_path(&fleet_name),
        &format!("h1-apply-{fleet_name}"),
        Duration::from_secs(10),
    )
    .map_err(|e| anyhow!("failed to acquire fleet state lock: {e}"))?;

    let state_path = state_file_path(&fleet_name);
    let managed = read_state(&state_path);
    let live = observe_live_fleet(&spec, managed.as_ref());
    let plan = fleet::compute_plan(&spec, &live, managed.as_ref())?;

    if plan.is_noop() {
        if args.json {
            println!(
                "{}",
                json!({ "fleet": fleet_name, "changed": false, "applied": 0 })
            );
        } else {
            println!("No changes. Fleet {:?} is already converged.", fleet_name);
        }
        return Ok(0);
    }

    if !args.json {
        print!("{}", plan.render_text());
    }
    if !confirm_action("Apply these fleet changes?", args.auto_approve)? {
        println!("Apply cancelled.");
        return Ok(1);
    }

    let mut applied = 0usize;
    for action in &plan.actions {
        match action {
            PlanAction::Create { name, node, .. } => {
                let agent = &spec.agents[name];
                let node_spec = node_spec_for(&spec, node);
                if !args.json {
                    println!("creating agent.{name} on {node}...");
                }
                launch_agent_on_node(&spec, &node_spec, name, agent, &run_id, args.json)?;
                applied += 1;
            }
            PlanAction::Heal { name, node, reason } => {
                let agent = &spec.agents[name];
                let node_spec = node_spec_for(&spec, node);
                if !args.json {
                    println!("healing agent.{name} on {node} ({reason})...");
                }
                stop_agent_on_node(&node_spec, name, true, args.json)?;
                launch_agent_on_node(&spec, &node_spec, name, agent, &run_id, args.json)?;
                applied += 1;
            }
            PlanAction::Update {
                name,
                node,
                reasons,
            } => {
                let agent = &spec.agents[name];
                let node_spec = node_spec_for(&spec, node);
                if !args.json {
                    println!(
                        "updating agent.{name} on {node} ({})...",
                        reasons.join(", ")
                    );
                }
                stop_agent_on_node(&node_spec, name, true, args.json)?;
                launch_agent_on_node(&spec, &node_spec, name, agent, &run_id, args.json)?;
                applied += 1;
            }
            PlanAction::Destroy { name, node, .. } => {
                let node_spec = node_spec_for(&spec, node);
                if !args.json {
                    println!("destroying agent.{name} on {node}...");
                }
                stop_agent_on_node(&node_spec, name, true, args.json)?;
                applied += 1;
            }
            PlanAction::RelationAdd { relation } => {
                let from_node = spec
                    .agents
                    .get(&relation.from)
                    .map(|a| a.node.as_str())
                    .unwrap_or("local");
                let to_node = spec
                    .agents
                    .get(&relation.to)
                    .map(|a| a.node.as_str())
                    .unwrap_or("local");
                if from_node == to_node {
                    let node_spec = node_spec_for(&spec, from_node);
                    if is_local_node(&node_spec) {
                        let kind = crate::wire::RelationKind::parse(&relation.kind)
                            .ok_or_else(|| anyhow!("unknown relation kind {}", relation.kind))?;
                        let edge = crate::wire::Edge {
                            from: relation.from.clone(),
                            kind,
                            to: relation.to.clone(),
                            cascade: relation.cascade && kind == crate::wire::RelationKind::Parent,
                        };
                        if let Ok(sock) = session::socket_for(&edge.from) {
                            let req = serde_json::to_value(crate::wire::Request::RelationAdd {
                                edge,
                                mirror: false,
                            })?;
                            let _ = request(&sock, req);
                        }
                    } else {
                        let mut rel_args = vec![
                            "relation".into(),
                            "add".into(),
                            relation.from.clone(),
                            relation.kind.clone(),
                            relation.to.clone(),
                        ];
                        if relation.cascade {
                            rel_args.push("--cascade".into());
                        }
                        let _ = exec_on_node(&node_spec, &rel_args);
                    }
                }
                applied += 1;
            }
            PlanAction::RelationRemove { relation } => {
                let from_node = spec
                    .agents
                    .get(&relation.from)
                    .map(|a| a.node.as_str())
                    .unwrap_or("local");
                let node_spec = node_spec_for(&spec, from_node);
                if is_local_node(&node_spec) {
                    if let Some(kind) = crate::wire::RelationKind::parse(&relation.kind)
                        && let Ok(sock) = session::socket_for(&relation.from)
                    {
                        let edge = crate::wire::Edge {
                            from: relation.from.clone(),
                            kind,
                            to: relation.to.clone(),
                            cascade: relation.cascade && kind == crate::wire::RelationKind::Parent,
                        };
                        let req = serde_json::to_value(crate::wire::Request::RelationRemove {
                            edge,
                            mirror: false,
                        })?;
                        let _ = request(&sock, req);
                    }
                } else {
                    let _ = exec_on_node(
                        &node_spec,
                        &[
                            "relation".into(),
                            "remove".into(),
                            relation.from.clone(),
                            relation.kind.clone(),
                            relation.to.clone(),
                        ],
                    );
                }
                applied += 1;
            }
        }
    }

    // Persist managed fleet state atomically.
    let mut managed_agents = BTreeMap::new();
    for (name, agent) in &spec.agents {
        managed_agents.insert(
            name.clone(),
            ManagedAgentState {
                name: name.clone(),
                node: agent.node.clone(),
                kind: agent.kind.clone(),
                model: agent.model.clone(),
                cwd: agent.cwd.clone(),
                ports: agent.ports.clone(),
            },
        );
    }
    let new_state = FleetStateFile {
        version: 1,
        fleet_name: fleet_name.clone(),
        manifest_path: manifest_path.display().to_string(),
        updated_ms: now_ms() as u64,
        agents: managed_agents,
        relations: spec.relations.clone(),
    };
    write_state_atomic(&state_path, &new_state)?;

    if args.json {
        println!(
            "{}",
            json!({
                "fleet": fleet_name,
                "changed": true,
                "applied": applied,
                "agents": spec.agents.len(),
            })
        );
    } else {
        println!(
            "Apply complete for fleet {:?} ({applied} action(s), {} managed agent(s)).",
            fleet_name,
            spec.agents.len()
        );
    }
    Ok(0)
}

/// `h1 destroy [-f h1.toml] [--auto-approve] [--force] [--json]`
pub(crate) fn destroy(args: DestroyArgs) -> Result<i32> {
    let manifest_path = resolve_manifest(args.file.as_deref())?;
    let spec = fleet::load_fleet_file(&manifest_path)?;
    let fleet_name = spec.name.clone().unwrap_or_else(|| "default".to_owned());
    let run_id = fleet_run_id(&fleet_name);
    let validated = fleet::validate_and_order(&spec)?;

    let _lock = StateLock::acquire(
        state_lock_path(&fleet_name),
        &format!("h1-destroy-{fleet_name}"),
        Duration::from_secs(10),
    )
    .map_err(|e| anyhow!("failed to acquire fleet state lock: {e}"))?;

    if !confirm_action(
        &format!(
            "Destroy {} agent(s) in fleet {:?}?",
            validated.teardown_order.len(),
            fleet_name
        ),
        args.auto_approve,
    )? {
        println!("Destroy cancelled.");
        return Ok(1);
    }

    let state_path = state_file_path(&fleet_name);
    let managed = read_state(&state_path);
    let mut destroyed = Vec::new();

    // Reverse DAG order so dependents/subordinates stop cleanly before their parents/prerequisites.
    for name in &validated.teardown_order {
        let node_name = &spec.agents[name].node;
        let node_spec = node_spec_for(&spec, node_name);
        if !args.json {
            println!("destroying agent.{name} on {node_name}...");
        }
        stop_agent_on_node(&node_spec, name, args.force || true, args.json)?;
        destroyed.push(name.clone());
    }
    // Also stop any extra managed agents from state file not in current manifest.
    if let Some(m) = &managed {
        for (old_name, old_agent) in &m.agents {
            if !spec.agents.contains_key(old_name) {
                let node_spec = node_spec_for(&spec, &old_agent.node);
                stop_agent_on_node(&node_spec, old_name, true, args.json)?;
                destroyed.push(old_name.clone());
            }
        }
    }

    // Release claimed ports/resources and remove fleet state file.
    let _ = resources::release(&session::session_dir(), Some(&run_id));
    let _ = fs::remove_file(&state_path);

    if args.json {
        println!(
            "{}",
            json!({
                "fleet": fleet_name,
                "destroyed": destroyed,
                "count": destroyed.len(),
            })
        );
    } else {
        println!(
            "Destroy complete for fleet {:?} ({} agent(s) torn down, ports/locks released).",
            fleet_name,
            destroyed.len()
        );
    }
    Ok(0)
}
