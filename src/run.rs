//! A battle plan in progress: its services, then its agent units.

use crate::engine::Houses;
use crate::env::Vars;
use crate::mux::Mux;
use crate::plan::{Check, Kind, Plan};
use crate::probe;
use crate::rules;
use crate::services::{Services, State};
use crate::units::{Job, Units};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// The result of a check that ran off the daemon thread.
pub enum Probed {
    Service {
        index: usize,
        pane: u64,
        ok: bool,
    },
    /// `tail` is what the check last printed, secret values masked.
    Done {
        unit: usize,
        ok: bool,
        tail: String,
    },
    House {
        name: String,
        ok: bool,
    },
}

pub type ProbeSink = Arc<dyn Fn(Probed) + Send + Sync>;

pub struct Run {
    pub plan: Plan,
    pub services: Services,
    pub units: Units,
    sink: ProbeSink,
}

impl Run {
    /// `dir` is where units keep their sessions.
    pub fn new(plan: Plan, dir: PathBuf, sink: ProbeSink) -> Run {
        Run {
            services: Services::new(&plan),
            units: Units::new(&plan, dir),
            plan,
            sink,
        }
    }

    pub fn tick(&mut self, mux: &mut Mux) {
        let mut services = Vec::new();
        self.services.tick(mux, &mut services);
        for job in services {
            let sink = self.sink.clone();
            std::thread::spawn(move || {
                let ok = probe::run(&job.check, &job.cwd, &job.env, probe::LIMIT).ok;
                sink(Probed::Service {
                    index: job.service,
                    pane: job.pane,
                    ok,
                });
            });
        }
        let mut units = Vec::new();
        self.units.tick(&self.plan, mux, &self.services, &mut units);
        for job in units {
            let sink = self.sink.clone();
            let env = self.plan.env_for(match &job {
                Job::Done { secrets, .. } | Job::House { secrets, .. } => secrets,
            });
            let scope = self.plan.scope.clone();
            std::thread::spawn(move || {
                sink(match job {
                    Job::Done {
                        unit,
                        check,
                        gates,
                        cwd,
                        secrets,
                    } => {
                        let said = done_check(check, gates, &cwd, &env);
                        let values: Vec<String> = secrets
                            .iter()
                            .filter_map(|name| env.get(name).cloned())
                            .collect();
                        Probed::Done {
                            unit,
                            ok: said.ok,
                            tail: crate::versions::mask(&said.tail, &values),
                        }
                    }
                    Job::House { name, check, .. } => Probed::House {
                        ok: probe::run(&check, &scope, &env, probe::LIMIT).ok,
                        name,
                    },
                });
            });
        }
    }

    pub fn probed(&mut self, mux: &mut Mux, result: Probed) {
        match result {
            Probed::Service { index, pane, ok } => self.services.probed(mux, index, pane, ok),
            Probed::Done { unit, ok, tail } => {
                if let Some((name, text)) = self.units.done_probed(unit, ok, &tail) {
                    // Typed as `h1 send` types it; a unit that just left
                    // has no one to tell.
                    if mux.send(&name, text.as_bytes()).is_ok() {
                        let _ = mux.send(&name, b"\r");
                    }
                    mux.event("not_done", &name, text);
                }
            }
            Probed::House { name, ok } => self.units.house_probed(&self.plan, mux, &name, ok),
        }
    }

    pub fn done(&mut self, unit: &str) -> Result<String, String> {
        self.units.claim(&self.plan, unit)
    }

    pub fn note(&mut self, unit: &str, text: &str) -> Result<String, String> {
        self.units.note(&self.plan, unit, text)
    }

    /// Set a production's queue cap on the live run: spawn one with
    /// `queue = 1`, look, then ask for more. Raising admits queued
    /// units on the next tick; lowering stops admission and kills
    /// nothing. The plan file is not touched.
    pub fn set_queue(&mut self, production: &str, queue: u32) -> Result<String, String> {
        if queue == 0 || queue > crate::plan::MAX_UNITS {
            return Err(format!("queue must be 1 to {}", crate::plan::MAX_UNITS));
        }
        let p = self
            .plan
            .productions
            .iter_mut()
            .find(|p| p.name == production)
            .ok_or_else(|| format!("no production {production}"))?;
        let Kind::Agent(a) = &mut p.kind else {
            return Err(format!("{production} is a service; it has no queue"));
        };
        let was = a.queue;
        a.queue = queue;
        Ok(format!("{production}: queue {was} -> {queue}"))
    }

    /// Anything still running or still to run.
    pub fn active(&self) -> bool {
        self.services.list.iter().any(|s| s.state != State::Failed) || !self.units.finished()
    }

    /// Nothing but agent units, and every one of them done. Such a run is
    /// over: looking at it no longer keeps it up.
    pub fn over(&self) -> bool {
        self.services.list.is_empty() && self.units.all_done()
    }

    pub fn status(&self) -> Value {
        let order: Vec<&str> = self
            .plan
            .productions
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        let now = Instant::now();
        let houses: Vec<Value> = self
            .units
            .houses
            .0
            .iter()
            .map(|h| {
                json!({
                    "name": h.name, "busy": h.busy, "slots": h.slots,
                    "down": Houses::is_down(h, now),
                })
            })
            .collect();
        let productions: Vec<Value> = self
            .plan
            .productions
            .iter()
            .map(|p| {
                let (kind, houses, units, queue, decide) = match &p.kind {
                    Kind::Service(_) => ("service", Vec::new(), 0, 0, false),
                    Kind::Agent(a) => {
                        let decide = a.decide.is_some();
                        ("agent", a.houses.clone(), a.units, a.queue, decide)
                    }
                };
                json!({
                    "name": p.name, "kind": kind, "after": p.after,
                    "houses": houses, "units": units, "part": p.part, "queue": queue,
                    "decide": decide,
                })
            })
            .collect();
        let restarts: u32 = self.services.list.iter().map(|s| s.restarts).sum();
        json!({
            "file": self.plan.file,
            "order": order,
            "productions": productions,
            "services": self.services.list,
            "units": self.units.list,
            "houses": houses,
            "kia": restarts + self.units.kia,
            "finished": self.units.finished(),
            "milestone": self.plan.observer.as_ref().map(|o| json!({"question": o.question, "round": self.units.round, "rounds": o.rounds, "met": self.units.met})),
            "observer": self.units.checks,
        })
    }
}

/// The plan's check, then every standing rule's: the first to fail decides,
/// and its `tail` says why, as the unit is told it.
fn done_check(
    check: Option<Check>,
    gates: Vec<rules::Rule>,
    cwd: &Path,
    env: &Vars,
) -> probe::Outcome {
    let run = |check: &Check| probe::run(check, cwd, env, probe::DONE_LIMIT);
    let check = check.unwrap_or(Check::None);
    let mut said = run(&check);
    if !said.ok {
        said.tail = match check {
            Check::File(f) => format!("the file {} does not exist.", f.display()),
            Check::Cmd(c) => format!("`{c}` failed: {}", said.tail.trim()),
            _ => "the done check failed.".to_owned(),
        };
        return said;
    }
    for rule in gates {
        let Some(command) = rule.check else { continue };
        said = run(&Check::Cmd(command));
        if !said.ok {
            said.tail = format!(
                "standing rule [{}] \"{}\" is not met: {}",
                rule.id,
                rule.text,
                said.tail.trim()
            );
            break;
        }
    }
    said
}
