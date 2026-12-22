//! `h1 produce FILE.bp`: launch or dry-run the flat fleet plan's productions.
//!
//! Each `pool` in the battleplan is a production. A pool whose worktree already
//! has a live unit is skipped; otherwise the pool wants `max` units. Dry-run by
//! default; `--run` spawns prototype instances (capped per pool by
//! `--attempt-cap`). Never run this against the real plan without review.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;
use battleplan::spec::{Pool, Spec};
use serde::Serialize;

use super::*;
use crate::agents::{AgentRec, ScanOptions};

/// One pool's production decision, shown by dry-run and recorded by `--run`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PoolPlan {
    pub pool: String,
    pub prototype: String,
    pub target: u32,
    pub live: usize,
    pub want: u32,
    pub spawned: u32,
    pub skipped_live: bool,
    pub capped: bool,
    pub worktree: Option<String>,
}

fn expand_tilde(path: &str) -> PathBuf {
    if let (Some(rest), Ok(home)) = (path.strip_prefix("~/"), std::env::var("HOME")) {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

fn constraint_str(constraints: &serde_json::Value, key: &str) -> Option<String> {
    constraints
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Units already live for a pool: agents in its worktree or named after it.
fn live_units(pool: &Pool, agents: &[AgentRec]) -> usize {
    let worktree = constraint_str(&pool.constraints, "worktree")
        .map(|w| expand_tilde(&w).to_string_lossy().into_owned());
    agents
        .iter()
        .filter(|a| {
            let name_hit = a
                .name
                .as_deref()
                .is_some_and(|n| n.contains(pool.name.as_str()));
            let cwd_hit = match (&worktree, &a.cwd) {
                (Some(w), Some(c)) => c == w,
                _ => false,
            };
            cwd_hit || name_hit
        })
        .count()
}

/// Plan every pool of the spec (no spawning).
pub(crate) fn plan_pools(spec: &Spec, agents: &[AgentRec], cap: u32) -> Vec<PoolPlan> {
    spec.pools
        .iter()
        .map(|pool| {
            let target = pool.max.unwrap_or(pool.min);
            let live = live_units(pool, agents);
            let want = target.saturating_sub(live as u32);
            let spawned = want.min(cap);
            PoolPlan {
                pool: pool.name.clone(),
                prototype: pool.prototype.clone(),
                target,
                live,
                want,
                spawned,
                skipped_live: want == 0,
                capped: spawned < want,
                worktree: constraint_str(&pool.constraints, "worktree"),
            }
        })
        .collect()
}

/// Spawn one instance of a prototype (open command, cwd, detached).
fn spawn_instance(name: &str, proto: &super::bp_proto::ProtoSpec) -> anyhow::Result<()> {
    let command = &proto.command;
    let Some(program) = command.first() else {
        anyhow::bail!("prototype {name} has no open command");
    };
    let mut cmd = Command::new(program);
    cmd.args(&command[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(cwd) = &proto.cwd {
        cmd.current_dir(cwd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
        .with_context(|| format!("failed to spawn {name} instance"))?;
    Ok(())
}

/// Run `h1 produce FILE.bp`: dry-run by default, spawn with `--run`.
pub(crate) fn run_bp(file: &Path, dry_run: bool, cap: u32) -> anyhow::Result<i32> {
    let spec = battleplan::load::load_file(file, &BTreeMap::new())
        .with_context(|| format!("failed to load battleplan {}", file.display()))?;
    let src = std::fs::read_to_string(file)
        .with_context(|| format!("failed to read battleplan {}", file.display()))?;
    let protos = super::bp_proto::prototypes(&src)?;
    let agents = agents::scan(&ScanOptions {
        probe: false,
        stalled_ms: 30_000,
    });
    let plans = plan_pools(&spec, &agents, cap);
    if !dry_run {
        for plan in &plans {
            let Some(proto) = protos.get(&plan.prototype) else {
                eprintln!("skip {}: no prototype {}", plan.pool, plan.prototype);
                continue;
            };
            for _ in 0..plan.spawned {
                spawn_instance(&plan.prototype, proto)?;
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&plans)?);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"
battleplan 1
defaults { model_policy = "system-one" sandbox = "local" }
provider "p" { type = "pi" }
model "m" { provider = "p" id = "pi" capabilities = ["chat"] }
prototype "u" { kind = "h1" role = "worker" model = "m" open { command = ["true"] } }
pool "full" { prototype = "u" min = 0 max = 3 quota = "local" constraints = { worktree = "~/x" } }
pool "idle" { prototype = "u" min = 0 max = 1 quota = "local" constraints = {} }
"#;

    fn spec() -> Spec {
        battleplan::load::load_str("t.bp", SRC, &BTreeMap::new()).unwrap()
    }

    fn agent(name: &str, cwd: &str) -> AgentRec {
        AgentRec {
            name: Some(name.to_string()),
            cwd: Some(cwd.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn live_pool_is_skipped_and_capped() {
        let spec = spec();
        let home = std::env::var("HOME").unwrap();
        let agents = vec![agent("full-1", &format!("{home}/x"))];
        let plans = plan_pools(&spec, &agents, 1);
        let full = plans.iter().find(|p| p.pool == "full").unwrap();
        assert_eq!(full.live, 1);
        assert_eq!(full.want, 2);
        assert!(full.capped);
        let idle = plans.iter().find(|p| p.pool == "idle").unwrap();
        assert_eq!(idle.want, 1);
        assert_eq!(idle.spawned, 1);
    }
}
