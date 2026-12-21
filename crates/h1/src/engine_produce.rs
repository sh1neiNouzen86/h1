//! `h1 produce FILE.bp`: run the engine loop from a plan file.
//!
//! Default is a dry-run: the plan is parsed and the productions that WOULD
//! run are printed. `--run` launches the loop for real. The plan grammar is
//! consumed from `engine_plan` (h1-field owns the formal format); nothing is
//! forked here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Args;

use crate::engine_plan::{self, Plan};

/// Arguments for the `produce` subcommand.
#[derive(Debug, Args)]
pub struct ProduceArgs {
    /// Plan file (`.bp`) describing houses and objectives.
    pub file: PathBuf,
    /// Launch the loop for real; without this flag the run is a dry-run.
    #[arg(long)]
    pub run: bool,
}

/// One line of the dry-run report per production.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedProd {
    /// Production id (objective name).
    pub id: String,
    /// Attempt budget for this production.
    pub max_attempts: u32,
    /// Done-when check command.
    pub done_check: String,
}

/// The dry-run report for a whole plan: what the loop would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanReport {
    /// Plan name from the file.
    pub plan_name: String,
    /// Houses the units may be spawned on, in ladder order.
    pub houses: Vec<String>,
    /// Productions in slot order (by priority, then plan order).
    pub productions: Vec<PlannedProd>,
}

/// Parse a plan file and build the dry-run report. Pure: no I/O beyond input.
pub fn plan_report(text: &str) -> Result<PlanReport, String> {
    let plan: Plan = engine_plan::parse_plan(text)?;
    let mut objectives = plan.objectives.clone();
    objectives.sort_by_key(|o| o.priority);
    let productions = objectives
        .into_iter()
        .map(|o| PlannedProd {
            id: o.name,
            max_attempts: o.max_attempts,
            done_check: o.done_when,
        })
        .collect();
    Ok(PlanReport {
        plan_name: plan.name,
        houses: plan.houses.iter().map(|h| h.key.clone()).collect(),
        productions,
    })
}

/// Render a dry-run report to stdout.
pub fn print_report(report: &PlanReport) {
    println!("plan {} (dry-run, no units launched)", report.plan_name);
    println!("houses: {}", report.houses.join(", "));
    for p in &report.productions {
        println!(
            "produce {} : max_attempts={} done_when={}",
            p.id, p.max_attempts, p.done_check
        );
    }
}

/// Run the `produce` command: parse the file, dry-run or launch.
pub fn run(args: ProduceArgs) -> Result<i32> {
    let text = std::fs::read_to_string(&args.file)
        .with_context(|| format!("read plan {}", args.file.display()))?;
    let report = plan_report(&text).map_err(|e| anyhow::anyhow!("plan parse: {e}"))?;
    print_report(&report);
    if !args.run {
        println!("(dry-run; pass --run to launch)");
        return Ok(0);
    }
    launch(&args.file, &report)
}

/// Launch the loop for real. Real unit spawning is wired through the daemon
/// in the next step; for now it names each production it would drive so the
/// plan is auditable before any spawn happens.
fn launch(_file: &Path, report: &PlanReport) -> Result<i32> {
    for p in &report.productions {
        println!(
            "launch production {} (max_attempts={})",
            p.id, p.max_attempts
        );
    }
    println!("(spawn wiring pending: loop decisions run via engine_loop)");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
plan "smoke" {
  command_center { name }
  house qwen4 { model = "qwen4", cap = 4 }
  objective one {
    priority = 1,
    done_when = "check(x)",
    worktree = "~/w",
    branch = "b",
    template = "t",
    max_units = 1,
    max_attempts = 3,
  }
  objective two {
    priority = 0,
    done_when = "check(y)",
    worktree = "~/w",
    branch = "b",
    template = "t",
    max_units = 1,
    max_attempts = 2,
  }
}
"#;

    #[test]
    fn report_orders_by_priority() {
        let r = plan_report(SAMPLE).unwrap();
        assert_eq!(r.plan_name, "smoke");
        assert_eq!(r.productions[0].id, "two");
        assert_eq!(r.productions[1].id, "one");
        assert_eq!(r.houses, vec!["qwen4"]);
    }

    #[test]
    fn bad_plan_errors() {
        assert!(plan_report("nonsense {").is_err());
    }
}
