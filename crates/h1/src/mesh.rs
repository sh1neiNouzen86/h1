//! Multi-node mesh transport (`--node <name|all>`) across `rustkammer`, `omarchy`, `bourbon`,
//! and any custom nodes configured in `~/.config/h1/nodes.toml` or `h1.toml`.
//!
//! Security: remote transport uses strictly multiplexed SSH (`ControlMaster=auto`, `BatchMode=yes`),
//! `bourbon` RPC, or authenticated HTTP/WebSocket bearer tokens — never unauthenticated `0.0.0.0`.

use std::collections::BTreeMap;

use ::battleplan::fleet::NodeSpec;
use serde::Deserialize;

use super::*;

#[derive(Debug, Default, Deserialize)]
struct NodesConfigFile {
    #[serde(default)]
    nodes: BTreeMap<String, NodeSpec>,
}

/// Local node hostname (fallback `"local"`).
pub(crate) fn local_node_name() -> String {
    if let Ok(h) = env::var("H1_NODE_NAME")
        && !h.trim().is_empty()
    {
        return h;
    }
    #[cfg(unix)]
    {
        if let Ok(h) = fs::read_to_string("/etc/hostname") {
            let trimmed = h.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local".to_owned())
}

/// Load known mesh nodes from `~/.config/h1/nodes.toml`, local `h1.toml`, and `~/.ssh/config`
/// aliases (`omarchy`, `bourbon`).
pub(crate) fn load_nodes() -> BTreeMap<String, NodeSpec> {
    let mut nodes = BTreeMap::new();
    nodes.insert(
        "local".to_owned(),
        NodeSpec {
            transport: "local".to_owned(),
            host: None,
            user: None,
            port: None,
            h1_bin: None,
            url: None,
            token_env: None,
        },
    );

    // Auto-discover SSH aliases `omarchy` and `bourbon` from ~/.ssh/config if present.
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let ssh_cfg = home.join(".ssh/config");
        if let Ok(text) = fs::read_to_string(&ssh_cfg) {
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed
                    .strip_prefix("Host ")
                    .or_else(|| trimmed.strip_prefix("host "))
                {
                    for alias in rest.split_whitespace() {
                        if matches!(alias, "omarchy" | "bourbon") {
                            nodes.entry(alias.to_owned()).or_insert_with(|| NodeSpec {
                                transport: "ssh".to_owned(),
                                host: Some(alias.to_owned()),
                                user: None,
                                port: None,
                                h1_bin: Some("h1".to_owned()),
                                url: None,
                                token_env: None,
                            });
                        }
                    }
                }
            }
        }
        // Explicit `~/.config/h1/nodes.toml` overrides auto-discovered entries.
        let cfg_path = home.join(".config/h1/nodes.toml");
        if let Ok(raw) = fs::read_to_string(&cfg_path)
            && let Ok(parsed) = toml::from_str::<NodesConfigFile>(&raw)
        {
            for (k, v) in parsed.nodes {
                nodes.insert(k, v);
            }
        }
    }

    // Current working directory `h1.toml` `[nodes]` also merges in.
    let cwd_manifest = PathBuf::from("h1.toml");
    if cwd_manifest.is_file()
        && let Ok(spec) = ::battleplan::fleet::load_fleet_file(&cwd_manifest)
    {
        for (k, v) in spec.nodes {
            nodes.insert(k, v);
        }
    }

    nodes
}

/// Resolve a named node (`"local"` or local hostname -> local transport; else configured or SSH alias).
pub(crate) fn resolve_node(name: &str) -> NodeSpec {
    let local_name = local_node_name();
    if name == "local" || name == local_name {
        return NodeSpec {
            transport: "local".to_owned(),
            host: None,
            user: None,
            port: None,
            h1_bin: None,
            url: None,
            token_env: None,
        };
    }
    let nodes = load_nodes();
    if let Some(found) = nodes.get(name) {
        return found.clone();
    }
    NodeSpec {
        transport: "ssh".to_owned(),
        host: Some(name.to_owned()),
        user: None,
        port: None,
        h1_bin: Some("h1".to_owned()),
        url: None,
        token_env: None,
    }
}

/// Strip `--node <val>` / `--node=<val>` from raw process argv so we can forward cleanly to remote `h1`.
pub(crate) fn strip_node_flag(argv: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--node" {
            i += 2;
            continue;
        }
        if argv[i].starts_with("--node=") {
            i += 1;
            continue;
        }
        out.push(argv[i].clone());
        i += 1;
    }
    out
}

/// Forward an interactive or non-interactive CLI invocation directly to a single remote node.
pub(crate) fn forward_to_node(node_name: &str, raw_args: &[String]) -> Result<i32> {
    let node = resolve_node(node_name);
    if node.transport == "local" {
        return Err(anyhow!("internal: local node should execute directly"));
    }
    let forwarded = strip_node_flag(raw_args);
    let is_interactive = forwarded
        .first()
        .is_some_and(|cmd| matches!(cmd.as_str(), "attach" | "foreground" | "run"));
    if is_interactive && node.transport == "ssh" {
        let host = node
            .host
            .as_deref()
            .ok_or_else(|| anyhow!("ssh node {node_name:?} missing host"))?;
        let target = match &node.user {
            Some(u) => format!("{u}@{host}"),
            None => host.to_owned(),
        };
        let remote_bin = node.h1_bin.as_deref().unwrap_or("h1");
        let quoted: Vec<String> = forwarded.iter().map(|a| shell_quote(a)).collect();
        let remote_cmd = format!(
            "PATH=\"$HOME/.local/bin:$HOME/.cargo/bin:$PATH\" {} {}",
            shell_quote(remote_bin),
            quoted.join(" ")
        );
        let mut cmd = Command::new("ssh");
        cmd.args(["-t", "-o", "ControlMaster=auto", "-o", "ControlPersist=5m"]);
        if let Some(port) = node.port {
            cmd.args(["-p", &port.to_string()]);
        }
        let status = cmd.arg(&target).arg(remote_cmd).status()?;
        return Ok(status.code().unwrap_or(1));
    }

    let out = crate::fleet::exec_on_node(&node, &forwarded)?;
    print!("{out}");
    let _ = io::stdout().flush();
    Ok(0)
}

fn shell_quote(s: &str) -> String {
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

/// Fan-out `--node all` for read/aggregation commands (`list`, `agents`, `map`, `doctor`).
pub(crate) fn run_all_nodes(subcommand: &str, raw_args: &[String]) -> Result<i32> {
    let local_name = local_node_name();
    let nodes = load_nodes();
    let remote_nodes: Vec<(String, NodeSpec)> = nodes
        .into_iter()
        .filter(|(k, v)| k != "local" && k != &local_name && v.transport != "local")
        .collect();
    let forwarded = strip_node_flag(raw_args);
    let wants_json = forwarded.iter().any(|a| a == "--json");

    if subcommand == "map" {
        return run_map_all_nodes(&local_name, &remote_nodes, &forwarded, wants_json);
    }

    let exe = env::current_exe().context("resolve h1 exe")?;
    let local_out = Command::new(&exe)
        .args(&forwarded)
        .stdin(std::process::Stdio::null())
        .output()?;
    let local_stdout = String::from_utf8_lossy(&local_out.stdout).into_owned();

    // Query remote nodes in parallel so `--node all` stays fast.
    let remote_results: Vec<(String, Result<String>)> = thread::scope(|scope| {
        let handles: Vec<_> = remote_nodes
            .iter()
            .map(|(name, spec)| {
                let name = name.clone();
                let spec = spec.clone();
                let fwd = forwarded.clone();
                scope.spawn(move || {
                    let res = crate::fleet::exec_on_node(&spec, &fwd);
                    (name, res)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    if wants_json && subcommand == "list" {
        let mut merged = Vec::new();
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(local_stdout.trim()) {
            for mut item in items {
                if let Value::Object(ref mut m) = item {
                    m.insert("node".into(), json!(local_name));
                }
                merged.push(item);
            }
        }
        for (node_name, res) in remote_results {
            if let Ok(raw) = res
                && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw.trim())
            {
                for mut item in items {
                    if let Value::Object(ref mut m) = item {
                        m.insert("node".into(), json!(node_name));
                    }
                    merged.push(item);
                }
            }
        }
        println!("{}", Value::Array(merged));
        return Ok(0);
    }

    if wants_json && subcommand == "agents" {
        let mut all_agents = Vec::new();
        if let Ok(mut reg) = serde_json::from_str::<Value>(local_stdout.trim())
            && let Some(arr) = reg.get_mut("agents").and_then(Value::as_array_mut)
        {
            for a in arr.iter_mut() {
                if let Value::Object(ref mut m) = *a {
                    m.insert("node".into(), json!(local_name));
                }
                all_agents.push(a.clone());
            }
        }
        for (node_name, res) in remote_results {
            if let Ok(raw) = res
                && let Ok(mut reg) = serde_json::from_str::<Value>(raw.trim())
                && let Some(arr) = reg.get_mut("agents").and_then(Value::as_array_mut)
            {
                for a in arr.iter_mut() {
                    if let Value::Object(ref mut m) = *a {
                        m.insert("node".into(), json!(node_name));
                    }
                    all_agents.push(a.clone());
                }
            }
        }
        println!("{}", json!({ "agents": all_agents }));
        return Ok(0);
    }

    // Human-readable multi-node grouped output.
    println!("=== node: {local_name} (local) ===");
    print!("{local_stdout}");
    let mut any_failed = !local_out.status.success();
    for (node_name, res) in remote_results {
        println!("\n=== node: {node_name} ===");
        match res {
            Ok(out) => print!("{out}"),
            Err(e) => {
                any_failed = true;
                println!("unreachable: {e}");
            }
        }
    }
    Ok(i32::from(any_failed && subcommand == "doctor"))
}

/// Build a unified multi-node `BattlefieldMap` merging local + remote nodes.
fn run_map_all_nodes(
    local_name: &str,
    remote_nodes: &[(String, NodeSpec)],
    forwarded: &[String],
    wants_json: bool,
) -> Result<i32> {
    let options = crate::agents::ScanOptions {
        probe: true,
        stalled_ms: 30_000,
    };
    let local_agents = crate::agents::scan(&options);
    let local_entries = session::entries();
    let (local_edges, _) = relations::all_edges();
    let generated_at = crate::agents::registry_now(Vec::new())
        .generated_at
        .unwrap_or_default();
    let mut merged = crate::map::build_map(
        &local_agents,
        &local_entries,
        &local_edges,
        None,
        generated_at,
    );
    // Tag local units with `node:<local_name>` zone prefix for multi-node clarity.
    for u in merged
        .command_centers
        .iter_mut()
        .chain(merged.units.iter_mut())
    {
        if !u.zone.starts_with("node:") {
            u.zone = format!("node:{local_name}/{}", u.zone);
        }
    }

    // Fetch remote `h1 map --json` in parallel.
    let remote_args = vec!["map".to_owned(), "--json".to_owned()];
    let remote_maps: Vec<(String, Result<String>)> = thread::scope(|scope| {
        let handles: Vec<_> = remote_nodes
            .iter()
            .map(|(name, spec)| {
                let name = name.clone();
                let spec = spec.clone();
                let rargs = remote_args.clone();
                scope.spawn(move || (name, crate::fleet::exec_on_node(&spec, &rargs)))
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    for (node_name, res) in remote_maps {
        let Ok(raw) = res else {
            continue;
        };
        let Ok(mut rmap) = serde_json::from_str::<crate::map::BattlefieldMap>(raw.trim()) else {
            continue;
        };
        for c in &mut rmap.command_centers {
            c.zone = format!("node:{node_name}/{}", c.zone);
            merged.command_centers.push(c.clone());
        }
        for u in &mut rmap.units {
            u.zone = format!("node:{node_name}/{}", u.zone);
            merged.units.push(u.clone());
        }
        for b in rmap.buildings {
            merged.buildings.push(b);
        }
        for e in rmap.edges {
            if !merged.edges.contains(&e) {
                merged.edges.push(e);
            }
        }
        for a in rmap.alerts {
            merged.alerts.push(a);
        }
    }

    // Recompute aggregate supply and zone summaries across all nodes.
    crate::map::recompute_summaries(&mut merged);

    let _ = forwarded;
    if wants_json {
        println!("{}", serde_json::to_string(&merged)?);
    } else {
        print!("{}", crate::map::render_hud(&merged));
        let _ = io::stdout().flush();
    }
    Ok(0)
}

/// Probe reachability + daemon status of all configured remote nodes (for `h1 doctor`).
pub(crate) fn probe_remote_nodes() -> Vec<(String, bool, String)> {
    let local_name = local_node_name();
    let remotes: Vec<(String, NodeSpec)> = load_nodes()
        .into_iter()
        .filter(|(k, v)| k != "local" && k != &local_name && v.transport != "local")
        .collect();
    thread::scope(|scope| {
        let handles: Vec<_> = remotes
            .into_iter()
            .map(|(name, spec)| {
                scope.spawn(move || {
                    let t0 = Instant::now();
                    match crate::fleet::exec_on_node(
                        &spec,
                        &["daemon".into(), "status".into(), "--json".into()],
                    ) {
                        Ok(out) => {
                            let ms = t0.elapsed().as_millis();
                            let detail = serde_json::from_str::<Value>(out.trim())
                                .ok()
                                .map(|v| {
                                    format!(
                                        "ok (daemon pid {}, {} sessions, {ms}ms)",
                                        v["pid"], v["session_count"]
                                    )
                                })
                                .unwrap_or_else(|| format!("ok ({ms}ms)"));
                            (name, true, detail)
                        }
                        Err(e) => (name, false, format!("unreachable/stopped: {e}")),
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}
