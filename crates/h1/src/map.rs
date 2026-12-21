//! `h1 map`: live StarCraft-inspired Battleplan battlefield map.
//!
//! Combines live `h1` sessions, live `h1 relation` edges, and an optional `.bp` battleplan
//! into a single tactical topology where every node is classified as:
//! - `command`: root orchestrator / Command Center (dispatches & verifies)
//! - `building`: production (`pool` / model factory) or upgrade (`upgrade`, legacy alias `service`)
//! - `unit`: active specialist agent session (or queued `.bp` harness)
//!
//! Supports both a compact terminal HUD (`h1 map`, `h1 map --watch 2`) and a versioned
//! JSON contract (`h1 map --json`) consumed by GUI/Web infinite-canvas clients.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::*;
use crate::agents::{AgentRec, ScanOptions};
use crate::wire::RelationKind;

#[derive(Debug, Args)]
pub(crate) struct MapArgs {
    /// Optional `.bp` battleplan file to overlay declared productions, upgrades and queued units.
    #[arg(value_name = "FILE.bp")]
    pub file: Option<PathBuf>,
    /// Print JSON (`version: 1` live battlefield map contract) instead of the tactical HUD.
    #[arg(long)]
    pub json: bool,
    /// Refresh the live battlefield map every N seconds.
    #[arg(long, value_name = "SECONDS")]
    pub watch: Option<u64>,
    /// Quiet time (ms) after which a unit counts as stalled.
    #[arg(long, default_value_t = 30_000, value_name = "MS")]
    pub stalled_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BattlefieldMap {
    pub version: u32,
    pub generated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battleplan: Option<String>,
    pub supply: Supply,
    pub command_centers: Vec<UnitNode>,
    pub buildings: Vec<BuildingNode>,
    pub units: Vec<UnitNode>,
    pub zones: Vec<ZoneSummary>,
    pub edges: Vec<MapEdge>,
    pub alerts: Vec<MapAlert>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Supply {
    pub used: usize,
    pub working: usize,
    pub asking: usize,
    pub stalled: usize,
    pub idle: usize,
    pub queued: usize,
    pub failed: usize,
    pub buildings: usize,
    pub zones: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BuildingNode {
    pub id: String,
    pub name: String,
    pub node_kind: String,
    /// `production` (model factory / `.bp` pool) or `service` (an upgrade; legacy value kept for the version 1 JSON contract).
    pub building_kind: String,
    /// SC2-inspired facility class: `Nexus`, `Barracks`, `Robotics`, `Starport`, `Supply`, `Infra`.
    pub class: String,
    /// Quota tier: `orchestrator`, `local`, `managed`, `scarce-gas`, `burst-free`, `infra`.
    pub quota: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rally_zone: Option<String>,
    pub active_units: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    pub unit_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UnitNode {
    pub name: String,
    pub node_kind: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub status: String,
    pub glyph: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u64>,
    pub zone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub building_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ZoneSummary {
    pub name: String,
    pub units: usize,
    pub working: usize,
    pub stalled: usize,
    pub asking: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MapEdge {
    pub from: String,
    pub kind: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MapAlert {
    pub level: String,
    pub target: String,
    pub reason: String,
}

fn state_glyph(status: &str) -> &'static str {
    match status {
        "working" | "up" => "●",
        "asking" => "◆",
        "stalled" => "◐",
        "idle" => "○",
        "queued" => "◌",
        "done" => "✓",
        "failed" | "gone" | "dead" | "exited" | "kia" => "■",
        "errored" => "!",
        "inferred" => "?",
        _ => "·",
    }
}

fn classify_facility(kind: &str, model: Option<&str>) -> (&'static str, &'static str, String) {
    let m = model.unwrap_or("").to_lowercase();
    if kind == "agy" || m.contains("gemini") {
        ("Nexus", "orchestrator", "nexus:gemini".into())
    } else if m.contains("codex") || kind == "codex" || m.contains("gpt-5") {
        (
            "Starport",
            "scarce-gas",
            format!("starport:{}", model.unwrap_or("codex")),
        )
    } else if m.contains("muse") || kind == "claude" || m.contains("claude") {
        (
            "Robotics",
            "managed",
            format!("robotics:{}", model.unwrap_or(kind)),
        )
    } else if m.contains("free-llm") {
        (
            "Supply",
            "burst-free",
            format!("supply:{}", model.unwrap_or("free-llm")),
        )
    } else if m.contains("llama-swap") || m.contains("qwen") || m.contains("ollama") {
        (
            "Barracks",
            "local",
            format!("barracks:{}", model.unwrap_or(kind)),
        )
    } else {
        (
            "Factory",
            "standard",
            format!("factory:{}", model.unwrap_or(kind)),
        )
    }
}

fn infer_zone(entry_cmd: Option<&[String]>, cwd: Option<&str>) -> String {
    if let Some(cmd) = entry_cmd {
        let joined = cmd.join(" ");
        if joined.contains("bourbon") && joined.contains(" vm ") {
            return "vm:omarchy".into();
        }
        if joined.contains("bourbon") && joined.contains(" host ") {
            return "host:bourbon".into();
        }
    }
    if let Some(cwd) = cwd {
        let leaf = Path::new(cwd)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(cwd);
        return format!("local:{leaf}");
    }
    "local".into()
}

fn parse_ctx_pct(context: &str) -> Option<f32> {
    let pct_pos = context.find('%')?;
    let prefix = &context[..pct_pos];
    let start = prefix
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|i| i + 1)
        .unwrap_or(0);
    prefix[start..].parse::<f32>().ok()
}

fn is_command_role(name: &str, role: Option<&str>, kind: &str, has_children: bool) -> bool {
    if matches!(
        role.unwrap_or("").to_lowercase().as_str(),
        "manager" | "commander" | "lead" | "orchestrator" | "coordinator"
    ) {
        return true;
    }
    name.contains("orchestrator") || name.contains("commander") || (kind == "agy" && has_children)
}

fn rel_kind_str(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Parent => "parent",
        RelationKind::Supervises => "supervises",
        RelationKind::DependsOn => "depends_on",
        RelationKind::PairsWith => "pairs_with",
    }
}

pub(crate) fn build_map(
    agents: &[AgentRec],
    entries: &[session::Entry],
    rel_edges: &[crate::wire::Edge],
    spec: Option<&battleplan::spec::Spec>,
    generated_at: String,
) -> BattlefieldMap {
    let entry_by_name: BTreeMap<&str, &session::Entry> =
        entries.iter().map(|e| (e.name.as_str(), e)).collect();

    let mut outgoing: BTreeSet<String> = BTreeSet::new();
    for edge in rel_edges {
        if matches!(edge.kind, RelationKind::Parent | RelationKind::Supervises) {
            outgoing.insert(edge.from.clone());
        }
    }
    for agent in agents.iter().filter(|a| a.managed) {
        if let Some(parent) = &agent.parent {
            outgoing.insert(parent.clone());
        }
    }

    let mut buildings_map: BTreeMap<String, BuildingNode> = BTreeMap::new();
    let mut bp_roots: BTreeSet<String> = BTreeSet::new();
    if let Some(spec) = spec {
        for team in &spec.teams {
            bp_roots.insert(team.root.clone());
        }
        for pool in &spec.pools {
            let id = format!("pool:{}", pool.name);
            buildings_map.insert(
                id.clone(),
                BuildingNode {
                    id,
                    name: pool.name.clone(),
                    node_kind: "building".into(),
                    building_kind: "production".into(),
                    class: pool.facility.clone().unwrap_or_else(|| "Barracks".into()),
                    quota: pool.quota.clone().unwrap_or_else(|| "pool".into()),
                    model: Some(pool.prototype.clone()),
                    rally_zone: pool
                        .rally
                        .clone()
                        .or_else(|| pool.zone.clone())
                        .or_else(|| pool.parent.clone()),
                    active_units: 0,
                    capacity: pool.max.or(Some(pool.min)),
                    unit_names: Vec::new(),
                },
            );
        }
        for svc in &spec.services {
            let id = format!("service:{}", svc.name);
            buildings_map.insert(
                id.clone(),
                BuildingNode {
                    id,
                    name: svc.name.clone(),
                    node_kind: "building".into(),
                    building_kind: "service".into(),
                    class: "Infra".into(),
                    quota: "infra".into(),
                    model: svc.command.first().cloned(),
                    rally_zone: svc.cwd.clone(),
                    active_units: 0,
                    capacity: svc.singleton.then_some(1),
                    unit_names: Vec::new(),
                },
            );
        }
    }

    let mut command_centers: Vec<UnitNode> = Vec::new();
    let mut units: Vec<UnitNode> = Vec::new();
    let mut edge_set: BTreeSet<MapEdge> = BTreeSet::new();
    let mut live_names: BTreeSet<String> = BTreeSet::new();

    for edge in rel_edges {
        edge_set.insert(MapEdge {
            from: edge.from.clone(),
            kind: rel_kind_str(edge.kind).into(),
            to: edge.to.clone(),
        });
    }

    for agent in agents.iter().filter(|a| a.managed) {
        let name = agent.name.clone().unwrap_or_else(|| "unnamed".into());
        live_names.insert(name.clone());
        let entry = entry_by_name.get(name.as_str()).copied();
        let kind = agent.kind.clone().unwrap_or_else(|| "program".into());
        let role = agent
            .role
            .clone()
            .or_else(|| entry.and_then(|e| e.role.clone()));
        let model = agent
            .model
            .clone()
            .or_else(|| entry.and_then(|e| e.model.clone()));
        let parent = agent
            .parent
            .clone()
            .or_else(|| entry.and_then(|e| e.parent.clone()));
        let status = agent.status.clone().unwrap_or_else(|| "up".into());
        let zone = infer_zone(
            entry.map(|e| e.command.as_slice()),
            agent
                .cwd
                .as_deref()
                .or_else(|| entry.and_then(|e| e.cwd.as_deref())),
        );
        let is_cmd = bp_roots.contains(&name)
            || is_command_role(&name, role.as_deref(), &kind, outgoing.contains(&name));

        if let Some(p) = &parent {
            edge_set.insert(MapEdge {
                from: p.clone(),
                kind: "parent".into(),
                to: name.clone(),
            });
        }

        let building_id = if is_cmd {
            None
        } else {
            let (class, quota, id) = classify_facility(&kind, model.as_deref());
            let b = buildings_map
                .entry(id.clone())
                .or_insert_with(|| BuildingNode {
                    id: id.clone(),
                    name: format!("{class} [{}]", model.as_deref().unwrap_or(&kind)),
                    node_kind: "building".into(),
                    building_kind: "production".into(),
                    class: class.into(),
                    quota: quota.into(),
                    model: model.clone(),
                    rally_zone: Some(zone.clone()),
                    active_units: 0,
                    capacity: None,
                    unit_names: Vec::new(),
                });
            b.active_units += 1;
            b.unit_names.push(name.clone());
            match &mut b.rally_zone {
                Some(existing) => {
                    if !existing.split(", ").any(|z| z == zone) {
                        existing.push_str(", ");
                        existing.push_str(&zone);
                    }
                }
                None => b.rally_zone = Some(zone.clone()),
            }
            edge_set.insert(MapEdge {
                from: id.clone(),
                kind: "produces".into(),
                to: name.clone(),
            });
            Some(id)
        };

        let node = UnitNode {
            name,
            node_kind: if is_cmd { "command" } else { "unit" }.into(),
            kind,
            role,
            model,
            glyph: state_glyph(&status).into(),
            status,
            context: agent.context.clone(),
            uptime: agent.uptime.clone(),
            pid: agent.pid,
            zone,
            building_id,
            parent,
            last: agent.last.clone(),
        };
        if is_cmd {
            command_centers.push(node);
        } else {
            units.push(node);
        }
    }

    // Add declared `.bp` harnesses that are not yet live as queued units.
    if let Some(spec) = spec {
        for harness in &spec.harnesses {
            if live_names.contains(&harness.name) {
                continue;
            }
            let model_label = match &harness.model {
                battleplan::spec::ModelRef::SystemOne => Some("system-one".into()),
                battleplan::spec::ModelRef::Catalog(label) => Some(label.clone()),
            };
            let is_cmd = bp_roots.contains(&harness.name);
            let node = UnitNode {
                name: harness.name.clone(),
                node_kind: if is_cmd { "command" } else { "unit" }.into(),
                kind: harness.kind.clone(),
                role: Some(harness.role.clone()),
                model: model_label,
                status: "queued".into(),
                glyph: state_glyph("queued").into(),
                context: None,
                uptime: None,
                pid: None,
                zone: "planned".into(),
                building_id: None,
                parent: harness.parent.clone(),
                last: None,
            };
            if is_cmd {
                command_centers.push(node);
            } else {
                units.push(node);
            }
        }
    }

    let mut zone_map: BTreeMap<String, ZoneSummary> = BTreeMap::new();
    let mut supply = Supply::default();
    let mut alerts: Vec<MapAlert> = Vec::new();

    for node in command_centers.iter().chain(units.iter()) {
        supply.used += 1;
        let z = zone_map
            .entry(node.zone.clone())
            .or_insert_with(|| ZoneSummary {
                name: node.zone.clone(),
                units: 0,
                working: 0,
                stalled: 0,
                asking: 0,
            });
        z.units += 1;
        match node.status.as_str() {
            "working" | "up" => {
                supply.working += 1;
                z.working += 1;
            }
            "asking" => {
                supply.asking += 1;
                z.asking += 1;
                alerts.push(MapAlert {
                    level: "action".into(),
                    target: node.name.clone(),
                    reason: "waiting on permission/dialog".into(),
                });
            }
            "stalled" => {
                supply.stalled += 1;
                z.stalled += 1;
                alerts.push(MapAlert {
                    level: "warn".into(),
                    target: node.name.clone(),
                    reason: "quiet past stall threshold".into(),
                });
            }
            "idle" => supply.idle += 1,
            "queued" => supply.queued += 1,
            "failed" | "gone" | "dead" | "exited" | "kia" => {
                supply.failed += 1;
                alerts.push(MapAlert {
                    level: "crit".into(),
                    target: node.name.clone(),
                    reason: format!("unit {}", node.status),
                });
            }
            "errored" => alerts.push(MapAlert {
                level: "warn".into(),
                target: node.name.clone(),
                reason: "agent reported an error".into(),
            }),
            _ => {}
        }
        if let Some(ctx) = &node.context
            && let Some(pct) = parse_ctx_pct(ctx)
            && pct >= 80.0
        {
            alerts.push(MapAlert {
                level: "warn".into(),
                target: node.name.clone(),
                reason: format!("high context pressure ({ctx})"),
            });
        }
    }

    let buildings: Vec<BuildingNode> = buildings_map.into_values().collect();
    let zones: Vec<ZoneSummary> = zone_map.into_values().collect();
    supply.buildings = buildings.len();
    supply.zones = zones.len();

    BattlefieldMap {
        version: 1,
        generated_at,
        battleplan: spec.map(|s| s.file.clone()),
        supply,
        command_centers,
        buildings,
        units,
        zones,
        edges: edge_set.into_iter().collect(),
        alerts,
    }
}

pub(crate) fn render_hud(map: &BattlefieldMap) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "H1 BATTLEFIELD  ·  Supply {} ({}● {}◆ {}◐ {}○ {}◌ {}■)  ·  Structures {}  ·  Zones {}  ·  Alerts {}\n",
        map.supply.used,
        map.supply.working,
        map.supply.asking,
        map.supply.stalled,
        map.supply.idle,
        map.supply.queued,
        map.supply.failed,
        map.supply.buildings,
        map.supply.zones,
        map.alerts.len(),
    ));
    if let Some(bp) = &map.battleplan {
        out.push_str(&format!("Battleplan: {bp}\n"));
    }

    if !map.command_centers.is_empty() {
        out.push_str("\nCOMMAND CENTER\n");
        for c in &map.command_centers {
            out.push_str(&format!(
                "  {} {:<18} {:<6} {:<12} {:<24} {:<13} {:<8} [{}]\n",
                c.glyph,
                c.name,
                c.kind,
                c.role.as_deref().unwrap_or("command"),
                c.model.as_deref().unwrap_or("-"),
                c.context.as_deref().unwrap_or("-"),
                c.uptime.as_deref().unwrap_or("-"),
                c.zone,
            ));
        }
    }

    if !map.buildings.is_empty() {
        out.push_str("\nPRODUCTIONS & UPGRADES\n");
        out.push_str(&format!(
            "  {:<10} {:<12} {:<28} {:<8} {:<16} {}\n",
            "CLASS", "QUOTA", "MODEL / TARGET", "ACTIVE", "RALLY", "UNITS"
        ));
        for b in &map.buildings {
            let cap = match b.capacity {
                Some(max) => format!("{}/{max}", b.active_units),
                None => format!("{}", b.active_units),
            };
            out.push_str(&format!(
                "  {:<10} {:<12} {:<28} {:<8} {:<16} {}\n",
                b.class,
                b.quota,
                b.model.as_deref().unwrap_or(&b.name),
                cap,
                b.rally_zone.as_deref().unwrap_or("-"),
                if b.unit_names.is_empty() {
                    "-".into()
                } else {
                    b.unit_names.join(", ")
                },
            ));
        }
    }

    if !map.units.is_empty() {
        out.push_str("\nTACTICAL ZONES & UNITS\n");
        for zone in &map.zones {
            let zone_units: Vec<&UnitNode> =
                map.units.iter().filter(|u| u.zone == zone.name).collect();
            if zone_units.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "  [{}] ({} units · {}● {}◐ {}◆)\n",
                zone.name,
                zone_units.len(),
                zone_units
                    .iter()
                    .filter(|u| u.status == "working" || u.status == "up")
                    .count(),
                zone_units.iter().filter(|u| u.status == "stalled").count(),
                zone_units.iter().filter(|u| u.status == "asking").count(),
            ));
            for u in zone_units {
                let order = u
                    .last
                    .as_deref()
                    .map(|s| format!("  │ {s}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "    {} {:<16} {:<5} {:<10} {:<13} {:<8}{order}\n",
                    u.glyph,
                    u.name,
                    u.kind,
                    u.role.as_deref().unwrap_or("unit"),
                    u.context.as_deref().unwrap_or("-"),
                    u.uptime.as_deref().unwrap_or("-"),
                ));
            }
        }
    }

    let delegation_edges: Vec<&MapEdge> =
        map.edges.iter().filter(|e| e.kind != "produces").collect();
    if !delegation_edges.is_empty() {
        out.push_str("\nDELEGATION & RELATIONS\n");
        for e in delegation_edges {
            out.push_str(&format!("  {} --{}--> {}\n", e.from, e.kind, e.to));
        }
    }

    if !map.alerts.is_empty() {
        out.push_str("\nTACTICAL ALERTS\n");
        for a in &map.alerts {
            out.push_str(&format!("  [{}] {}: {}\n", a.level, a.target, a.reason));
        }
    }

    out
}

/// Recompute aggregate supply and zone summaries after merging multiple nodes into one map.
pub(crate) fn recompute_summaries(map: &mut BattlefieldMap) {
    let mut zone_map: BTreeMap<String, ZoneSummary> = BTreeMap::new();
    let mut supply = Supply::default();
    for node in map.command_centers.iter().chain(map.units.iter()) {
        supply.used += 1;
        let z = zone_map
            .entry(node.zone.clone())
            .or_insert_with(|| ZoneSummary {
                name: node.zone.clone(),
                units: 0,
                working: 0,
                stalled: 0,
                asking: 0,
            });
        z.units += 1;
        match node.status.as_str() {
            "working" | "up" => {
                supply.working += 1;
                z.working += 1;
            }
            "asking" => {
                supply.asking += 1;
                z.asking += 1;
            }
            "stalled" => {
                supply.stalled += 1;
                z.stalled += 1;
            }
            "idle" => supply.idle += 1,
            "queued" => supply.queued += 1,
            "failed" | "gone" | "dead" | "exited" => supply.failed += 1,
            _ => {}
        }
    }
    map.zones = zone_map.into_values().collect();
    supply.buildings = map.buildings.len();
    supply.zones = map.zones.len();
    map.supply = supply;
}

pub(crate) fn run(args: MapArgs) -> Result<i32> {
    let spec = match &args.file {
        Some(path) => Some(battleplan::load::load_file(path, &BTreeMap::new())?),
        None => None,
    };
    let options = ScanOptions {
        probe: true,
        stalled_ms: args.stalled_ms,
    };
    loop {
        let agents = agents::scan(&options);
        let entries = session::entries();
        let (rel_edges, _) = relations::all_edges();
        let generated_at = agents::registry_now(Vec::new())
            .generated_at
            .unwrap_or_default();
        let map = build_map(&agents, &entries, &rel_edges, spec.as_ref(), generated_at);
        if args.json {
            println!("{}", serde_json::to_string(&map)?);
        } else {
            let hud = render_hud(&map);
            if args.watch.is_some() {
                // Zero-flicker synchronized redraw: home cursor + clear-to-EOL per line + clear remainder.
                let mut frame = String::with_capacity(hud.len() + 64);
                frame.push_str("\x1b[?2026h\x1b[H");
                for line in hud.lines() {
                    frame.push_str(line);
                    frame.push_str("\x1b[K\n");
                }
                frame.push_str("\x1b[J\x1b[?2026l");
                print!("{frame}");
            } else {
                print!("{hud}");
            }
            let _ = io::stdout().flush();
        }
        match args.watch {
            Some(seconds) => thread::sleep(Duration::from_secs(seconds.max(1))),
            None => return Ok(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_sc2_command_buildings_and_units_from_live_agents() {
        let agents = vec![
            AgentRec {
                kind: Some("agy".into()),
                name: Some("bl-orchestrator".into()),
                role: Some("manager".into()),
                status: Some("working".into()),
                cwd: Some("/home/shin/Work".into()),
                managed: true,
                ..AgentRec::default()
            },
            AgentRec {
                kind: Some("pi".into()),
                name: Some("bl-api".into()),
                role: Some("worker".into()),
                parent: Some("bl-orchestrator".into()),
                model: Some("llama-swap/qwen4-35b-a3b".into()),
                status: Some("working".into()),
                context: Some("18K (53.7%)".into()),
                cwd: Some("/home/shin/Work".into()),
                managed: true,
                ..AgentRec::default()
            },
            AgentRec {
                kind: Some("codex".into()),
                name: Some("bl-surgeon".into()),
                role: Some("reviewer".into()),
                parent: Some("bl-orchestrator".into()),
                model: Some("codex/gpt-5".into()),
                status: Some("asking".into()),
                context: Some("84%".into()),
                cwd: Some("/home/shin/Work/bl-desk".into()),
                managed: true,
                ..AgentRec::default()
            },
        ];
        let entries = vec![session::Entry {
            name: "bl-api".into(),
            pid: 100,
            socket: "/tmp/bl-api.sock".into(),
            command: vec![
                "bourbon".into(),
                "--yes".into(),
                "vm".into(),
                "exec".into(),
                "--".into(),
                "pi".into(),
            ],
            cwd: Some("/home/shin/Work".into()),
            title: None,
            cols: 150,
            rows: 40,
            started_ms: 0,
            role: Some("worker".into()),
            parent: Some("bl-orchestrator".into()),
            model: Some("llama-swap/qwen4-35b-a3b".into()),
            brief: None,
            resume_log: None,
            new_cmd: None,
            ready_regex: None,
            auto_rearm: false,
            env_names: vec![],
            child_pid: None,
            daemon: false,
        }];
        let map = build_map(&agents, &entries, &[], None, "2026-12-18T03:00:00Z".into());
        assert_eq!(map.command_centers.len(), 1);
        assert_eq!(map.command_centers[0].node_kind, "command");
        assert_eq!(map.units.len(), 2);
        assert_eq!(map.buildings.len(), 2);
        assert!(
            map.buildings
                .iter()
                .any(|b| b.class == "Barracks" && b.quota == "local")
        );
        assert!(
            map.buildings
                .iter()
                .any(|b| b.class == "Starport" && b.quota == "scarce-gas")
        );
        assert!(
            map.units
                .iter()
                .any(|u| u.name == "bl-api" && u.zone == "vm:omarchy")
        );
        assert!(
            map.alerts
                .iter()
                .any(|a| a.target == "bl-surgeon" && a.level == "action")
        );
        assert!(
            map.alerts
                .iter()
                .any(|a| a.target == "bl-surgeon" && a.reason.contains("high context"))
        );
        let hud = render_hud(&map);
        assert!(hud.contains("H1 BATTLEFIELD"));
        assert!(hud.contains("PRODUCTIONS & UPGRADES"));
        assert!(hud.contains("Barracks"));
        assert!(hud.contains("Starport"));
    }
}
