//! `h1 produce`: stamp N workers from one node definition (`node.toml`).
//!
//! Probes every provider, spreads units round-robin across the answering
//! ones under per-provider and global caps, queues the overflow in a run
//! state file, launches ready units through `commands::open`, and closes
//! finished workers through `lifecycle::reap` so the queue advances.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::process::Stdio;
use std::time::Instant;

use h1_store::StateLock;

use super::*;

#[derive(Debug, Args)]
pub(crate) struct ProduceArgs {
    /// Node definition file (TOML): [node], [limits], [[providers]].
    #[arg(value_name = "NODE_TOML")]
    pub file: PathBuf,
    /// Units to produce. Defaults to one per enabled provider.
    #[arg(long, value_name = "N")]
    pub count: Option<usize>,
    /// Print the plan as JSON and start nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Launch pools with no live unit (`.bp` plans only; dry-run is the default).
    #[arg(long)]
    pub run: bool,
    /// Per-pool cap on instances started by `--run` (`.bp` plans only).
    #[arg(long, default_value_t = 3, value_name = "N")]
    pub attempt_cap: u32,
    /// Global cap on concurrently running workers (overrides [limits]).
    #[arg(long, value_name = "N")]
    pub max_workers: Option<usize>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeFile {
    node: NodeSpec,
    #[serde(default)]
    limits: Limits,
    providers: Vec<ProviderSpec>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeSpec {
    name: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    brief: Option<String>,
    cmd: String,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    #[serde(default)]
    max_workers: Option<usize>,
    #[serde(default)]
    per_provider_default: Option<usize>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderSpec {
    name: String,
    kind: String,
    #[serde(default)]
    health_url: Option<String>,
    #[serde(default)]
    probe: Option<String>,
    models: Vec<String>,
    #[serde(default)]
    cap: Option<usize>,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

fn load_node_file(path: &Path) -> Result<NodeFile> {
    let text =
        fs::read_to_string(path).with_context(|| format!("read node file {}", path.display()))?;
    let spec: NodeFile =
        toml::from_str(&text).with_context(|| format!("parse node file {}", path.display()))?;
    validate(&spec)?;
    Ok(spec)
}

fn validate(spec: &NodeFile) -> Result<()> {
    let node = &spec.node;
    if node.name.is_empty()
        || !node
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        anyhow::bail!("node.name must be non-empty [A-Za-z0-9._-]");
    }
    if node.cmd.trim().is_empty() {
        anyhow::bail!("node.cmd must not be empty");
    }
    if node.cmd.to_ascii_lowercase().contains("claude") {
        anyhow::bail!("node.cmd must not use the Claude Code harness");
    }
    for (label, value) in [
        ("limits.max_workers", spec.limits.max_workers),
        (
            "limits.per_provider_default",
            spec.limits.per_provider_default,
        ),
    ] {
        if value == Some(0) {
            anyhow::bail!("{label} must be at least 1");
        }
    }
    if spec.providers.is_empty() {
        anyhow::bail!("at least one [[providers]] entry is required");
    }
    if !spec.providers.iter().any(|p| p.enabled) {
        anyhow::bail!("at least one provider must be enabled");
    }
    for p in &spec.providers {
        validate_provider(p)?;
    }
    Ok(())
}

fn validate_provider(p: &ProviderSpec) -> Result<()> {
    if p.name.trim().is_empty() {
        anyhow::bail!("provider name must not be empty");
    }
    let lower_name = p.name.to_ascii_lowercase();
    if lower_name.contains("google") || lower_name.contains("gemini") {
        anyhow::bail!(
            "provider {}: Google/Gemini providers are not allowed",
            p.name
        );
    }
    if p.kind != "pi" && p.kind != "muse" {
        anyhow::bail!("provider {}: kind must be pi or muse", p.name);
    }
    if p.cap == Some(0) {
        anyhow::bail!("provider {}: cap must be at least 1", p.name);
    }
    if p.enabled && p.health_url.is_none() && p.probe.is_none() {
        anyhow::bail!("provider {}: set health_url or probe", p.name);
    }
    if p.models.is_empty() {
        anyhow::bail!("provider {}: pin at least one model id", p.name);
    }
    for model in &p.models {
        let lower = model.to_ascii_lowercase();
        if lower.starts_with("auto") {
            anyhow::bail!("provider {}: model {model} is not a pinned id", p.name);
        }
        if lower.contains("google") || lower.contains("gemini") {
            anyhow::bail!("provider {}: model {model} is not allowed", p.name);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize)]
struct ProbeResult {
    provider: String,
    kind: String,
    answering: bool,
    detail: String,
}

fn probe_provider(p: &ProviderSpec) -> ProbeResult {
    let result = if !p.enabled {
        Err("disabled".to_owned())
    } else if let Some(url) = &p.health_url {
        http_probe(url)
    } else if let Some(cmd) = &p.probe {
        command_probe(cmd)
    } else {
        Err("no health_url or probe".to_owned())
    };
    match result {
        Ok(detail) => ProbeResult {
            provider: p.name.clone(),
            kind: p.kind.clone(),
            answering: true,
            detail,
        },
        Err(detail) => ProbeResult {
            provider: p.name.clone(),
            kind: p.kind.clone(),
            answering: false,
            detail,
        },
    }
}

/// Any HTTP response means the provider is answering; only a refused,
/// timed-out, or unparseable connection drops it.
fn http_probe(url: &str) -> std::result::Result<String, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "health_url must be http:// (use probe for https)".to_owned())?;
    let (host_port, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    let addr = host_port
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or_else(|| format!("cannot resolve {host_port}"))?;
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let request = format!("GET {path} HTTP/1.0\r\nHost: {host_port}\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 512];
    let read = stream.read(&mut buf).map_err(|e| e.to_string())?;
    if read == 0 {
        return Err("empty HTTP response".to_owned());
    }
    let text = String::from_utf8_lossy(&buf[..read]);
    let status = text.lines().next().unwrap_or("").trim().to_owned();
    if status.starts_with("HTTP/") {
        Ok(status)
    } else {
        Err(format!("unexpected response: {status}"))
    }
}

fn command_probe(cmd: &str) -> std::result::Result<String, String> {
    let mut command = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok("probe ok".to_owned()),
            Ok(Some(status)) => return Err(format!("probe exited {status}")),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("probe timed out".to_owned());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PlanUnit {
    index: usize,
    name: String,
    provider: String,
    kind: String,
    model: String,
    cmd: Vec<String>,
    status: String,
}

fn provider_cap(spec: &NodeFile, p: &ProviderSpec) -> usize {
    p.cap
        .or(spec.limits.per_provider_default)
        .unwrap_or(usize::MAX)
}

fn render_cmd(
    spec: &NodeFile,
    unit_name: &str,
    index: usize,
    p: &ProviderSpec,
    model: &str,
) -> Vec<String> {
    let brief = spec.node.brief.clone().unwrap_or_default();
    let cwd = spec.node.cwd.clone().unwrap_or_default();
    let role = spec
        .node
        .role
        .clone()
        .unwrap_or_else(|| "worker".to_owned());
    spec.node
        .cmd
        .replace("{provider}", &p.name)
        .replace("{model}", model)
        .replace("{name}", unit_name)
        .replace("{brief}", &brief)
        .replace("{cwd}", &cwd)
        .replace("{role}", &role)
        .replace("{index}", &index.to_string())
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Round-robin across answering providers. A unit is `ready` when its
/// provider and the global cap both have a free slot, else `queued`
/// against the provider the rotation reached.
fn plan_units(
    spec: &NodeFile,
    answering: &[ProviderSpec],
    count: usize,
    max_workers: usize,
    running: &HashMap<String, usize>,
    start_index: usize,
) -> Vec<PlanUnit> {
    let mut assigned: HashMap<String, usize> = HashMap::new();
    let mut ready_total: usize = running.values().sum();
    let mut cursor = 0usize;
    let mut units = Vec::new();
    for offset in 0..count {
        let index = start_index + offset;
        let mut chosen = None;
        for step in 0..answering.len() {
            let at = (cursor + step) % answering.len();
            let p = &answering[at];
            let used = running.get(&p.name).copied().unwrap_or(0)
                + assigned.get(&p.name).copied().unwrap_or(0);
            if used < provider_cap(spec, p) && ready_total < max_workers {
                chosen = Some(at);
                break;
            }
        }
        let (at, status) = match chosen {
            Some(at) => (at, "ready"),
            None => (cursor % answering.len(), "queued"),
        };
        cursor = at + 1;
        let p = &answering[at];
        let seen = assigned.entry(p.name.clone()).or_insert(0);
        let model = p.models[*seen % p.models.len()].clone();
        *seen += 1;
        if status == "ready" {
            ready_total += 1;
        }
        let name = format!("{}-{}", spec.node.name, index + 1);
        units.push(PlanUnit {
            index,
            cmd: render_cmd(spec, &name, index, p, &model),
            name,
            provider: p.name.clone(),
            kind: p.kind.clone(),
            model,
            status: status.to_owned(),
        });
    }
    units
}

fn answering_providers(spec: &NodeFile) -> (Vec<ProbeResult>, Vec<ProviderSpec>) {
    let probes: Vec<ProbeResult> = spec.providers.iter().map(probe_provider).collect();
    let answering = spec
        .providers
        .iter()
        .zip(&probes)
        .filter(|(_, probe)| probe.answering)
        .map(|(p, _)| p.clone())
        .collect();
    (probes, answering)
}

fn effective_count(spec: &NodeFile, args: &ProduceArgs) -> Result<usize> {
    let count = args
        .count
        .unwrap_or_else(|| spec.providers.iter().filter(|p| p.enabled).count());
    if count == 0 {
        anyhow::bail!("--count must be at least 1");
    }
    Ok(count)
}

fn effective_max_workers(spec: &NodeFile, args: &ProduceArgs, count: usize) -> Result<usize> {
    let max = args
        .max_workers
        .or(spec.limits.max_workers)
        .unwrap_or(count);
    if max == 0 {
        anyhow::bail!("--max-workers must be at least 1");
    }
    Ok(max)
}

pub(crate) fn run(args: ProduceArgs) -> Result<i32> {
    if args
        .file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("bp"))
    {
        let dry_run = !args.run && !args.dry_run;
        return super::produce_bp::run_bp(&args.file, dry_run, args.attempt_cap);
    }
    let spec = load_node_file(&args.file)?;
    let count = effective_count(&spec, &args)?;
    let max_workers = effective_max_workers(&spec, &args, count)?;
    let (probes, answering) = answering_providers(&spec);
    if answering.is_empty() {
        let details: Vec<String> = probes
            .iter()
            .map(|p| format!("{}: {}", p.provider, p.detail))
            .collect();
        anyhow::bail!("no provider is answering ({})", details.join("; "));
    }
    let units = plan_units(&spec, &answering, count, max_workers, &HashMap::new(), 0);
    if args.dry_run {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "node": spec.node.name,
                "count": count,
                "max_workers": max_workers,
                "providers": probes,
                "units": units,
            }))?
        );
        return Ok(0);
    }
    reconcile(&spec)?;
    promote(&spec, &answering, max_workers)?;
    let state = enqueue(&spec, &answering, count, max_workers)?;
    let failures = launch_ready(&spec, &args)?;
    let state = read_state(&spec.node.name).unwrap_or(state);
    print_state(&state);
    Ok(if failures > 0 { 1 } else { 0 })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct RunState {
    node: String,
    run_id: String,
    units: Vec<PlanUnit>,
    updated_unix: u64,
}

fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn run_id(node: &str) -> String {
    format!("produce-{}", safe_name(node))
}

fn state_path(node: &str) -> PathBuf {
    session::session_dir().join(format!("produce-{}.state.json", safe_name(node)))
}

fn state_lock_path(node: &str) -> PathBuf {
    session::session_dir().join(format!("produce-{}.state.lock", safe_name(node)))
}

fn read_state(node: &str) -> Option<RunState> {
    let bytes = fs::read(state_path(node)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_state(state: &RunState) -> Result<()> {
    let path = state_path(&state.node);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(state)?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Units holding a cap slot: ready to launch, launching, or running.
fn active_counts(state: &RunState) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for unit in state
        .units
        .iter()
        .filter(|u| matches!(u.status.as_str(), "ready" | "launching" | "running"))
    {
        *counts.entry(unit.provider.clone()).or_insert(0) += 1;
    }
    counts
}

/// Record `count` new units in the run state file under the state lock.
/// Units within caps are `ready`, the rest stay `queued` until a slot
/// frees. The state file itself is claimed in the resources registry
/// under the run id, so `h1 release --run produce-<node>` tears it down.
fn enqueue(
    spec: &NodeFile,
    answering: &[ProviderSpec],
    count: usize,
    max_workers: usize,
) -> Result<RunState> {
    let dir = session::session_dir();
    fs::create_dir_all(&dir)?;
    let _lock = StateLock::acquire(
        state_lock_path(&spec.node.name),
        &format!("h1-produce-{}", spec.node.name),
        Duration::from_secs(10),
    )?;
    let mut state = read_state(&spec.node.name).unwrap_or_else(|| RunState {
        node: spec.node.name.clone(),
        run_id: run_id(&spec.node.name),
        units: Vec::new(),
        updated_unix: 0,
    });
    let start_index = state.units.iter().map(|u| u.index + 1).max().unwrap_or(0);
    let running = active_counts(&state);
    let units = plan_units(spec, answering, count, max_workers, &running, start_index);
    state.units.extend(units);
    state.updated_unix = resources::now_unix();
    write_state(&state)?;
    let value = state_path(&state.node).display().to_string();
    resources::transact(&dir, |items| {
        Ok(resources::claim(
            items,
            resources::Kind::Tmp,
            &value,
            &state.run_id,
        ))
    })?;
    Ok(state)
}

fn update_state(node: &str, mutate: impl FnOnce(&mut RunState)) -> Result<Option<RunState>> {
    let _lock = StateLock::acquire(
        state_lock_path(node),
        &format!("h1-produce-{node}"),
        Duration::from_secs(10),
    )?;
    let Some(mut state) = read_state(node) else {
        return Ok(None);
    };
    mutate(&mut state);
    state.updated_unix = resources::now_unix();
    write_state(&state)?;
    Ok(Some(state))
}

fn session_alive(name: &str) -> bool {
    session::socket_for(name)
        .map(|socket| {
            commands::request_with_timeout(
                &socket,
                json!({ "op": "screen" }),
                Duration::from_millis(500),
            )
            .is_ok()
        })
        .unwrap_or(false)
}

/// Close finished workers through `lifecycle::reap`, then free their
/// slots: running units whose session is gone are done, and a unit
/// left `launching` by a crashed produce is running if its session
/// answers, else ready to launch again.
fn reconcile(spec: &NodeFile) -> Result<()> {
    let Some(state) = read_state(&spec.node.name) else {
        return Ok(());
    };
    let names: Vec<String> = state
        .units
        .iter()
        .filter(|u| matches!(u.status.as_str(), "running" | "launching"))
        .map(|u| u.name.clone())
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    let _ = lifecycle::reap_names(names.clone());
    let alive: HashMap<String, bool> = names
        .iter()
        .map(|name| (name.clone(), session_alive(name)))
        .collect();
    update_state(&spec.node.name, move |state| {
        for unit in &mut state.units {
            let is_alive = alive.get(&unit.name).copied().unwrap_or(false);
            match unit.status.as_str() {
                "running" if !is_alive => unit.status = "done".to_owned(),
                "launching" => {
                    unit.status = if is_alive { "running" } else { "ready" }.to_owned();
                }
                _ => {}
            }
        }
    })?;
    Ok(())
}

/// Advance queued units to ready while provider and global caps allow.
/// Only providers answering on this run can take new units.
fn promote(spec: &NodeFile, answering: &[ProviderSpec], max_workers: usize) -> Result<()> {
    let caps: HashMap<String, usize> = answering
        .iter()
        .map(|p| (p.name.clone(), provider_cap(spec, p)))
        .collect();
    update_state(&spec.node.name, move |state| {
        let mut counts = active_counts(state);
        let mut total: usize = counts.values().sum();
        for unit in &mut state.units {
            if unit.status != "queued" {
                continue;
            }
            let Some(cap) = caps.get(&unit.provider) else {
                continue;
            };
            let used = counts.get(&unit.provider).copied().unwrap_or(0);
            if used < *cap && total < max_workers {
                unit.status = "ready".to_owned();
                *counts.entry(unit.provider.clone()).or_insert(0) += 1;
                total += 1;
            }
        }
    })?;
    Ok(())
}

fn brief_path(spec: &NodeFile, args: &ProduceArgs) -> Option<String> {
    let brief = spec.node.brief.as_ref()?;
    let path = Path::new(brief);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(parent) = args.file.parent().filter(|p| !p.as_os_str().is_empty()) {
        parent.join(path)
    } else {
        path.to_path_buf()
    };
    let absolute = if joined.is_absolute() {
        joined
    } else {
        env::current_dir().ok()?.join(joined)
    };
    Some(absolute.display().to_string())
}

fn launch_unit(spec: &NodeFile, args: &ProduceArgs, unit: &PlanUnit) -> Result<i32> {
    commands::open(OpenArgs {
        name: Some(unit.name.clone()),
        title: Some(format!("h1: {}", unit.name)),
        cols: 150,
        rows: 40,
        cwd: spec.node.cwd.as_ref().map(PathBuf::from),
        env: vec![
            ("H1_PRODUCE_NODE".to_owned(), spec.node.name.clone()),
            ("H1_PRODUCE_PROVIDER".to_owned(), unit.provider.clone()),
            ("H1_PRODUCE_MODEL".to_owned(), unit.model.clone()),
            ("H1_PRODUCE_UNIT".to_owned(), unit.name.clone()),
        ],
        record: None,
        detached: true,
        quick_edit: false,
        terminal: None,
        timeout: 20,
        json: false,
        graph: GraphArgs {
            role: Some(
                spec.node
                    .role
                    .clone()
                    .unwrap_or_else(|| "worker".to_owned()),
            ),
            parent: None,
            model: Some(format!("{}/{}", unit.provider, unit.model)),
        },
        renew: RenewArgs {
            brief: brief_path(spec, args),
            ..RenewArgs::default()
        },
        command: unit.cmd.iter().map(OsString::from).collect(),
    })
}

/// Launch every ready unit, claiming each under the state lock first
/// so a second produce cannot launch the same unit twice. Returns
/// how many launches failed; those units are marked failed.
fn launch_ready(spec: &NodeFile, args: &ProduceArgs) -> Result<usize> {
    let mut failures = 0;
    loop {
        let mut claimed = None;
        update_state(&spec.node.name, |state| {
            if let Some(unit) = state.units.iter_mut().find(|u| u.status == "ready") {
                unit.status = "launching".to_owned();
                claimed = Some(unit.clone());
            }
        })?;
        let Some(unit) = claimed else {
            break;
        };
        let status = match launch_unit(spec, args, &unit) {
            Ok(_) => "running",
            Err(error) if error.to_string().contains("already running") => "running",
            Err(error) => {
                eprintln!("produce: failed to launch {}: {error}", unit.name);
                failures += 1;
                "failed"
            }
        };
        update_state(&spec.node.name, |state| {
            if let Some(unit) = state.units.iter_mut().find(|u| u.name == unit.name) {
                unit.status = status.to_owned();
            }
        })?;
    }
    Ok(failures)
}

fn print_state(state: &RunState) {
    for unit in &state.units {
        println!(
            "{} {} {} {} {}",
            unit.status,
            unit.name,
            unit.provider,
            unit.model,
            unit.cmd.join(" ")
        );
    }
    println!("state {}", state_path(&state.node).display());
}
