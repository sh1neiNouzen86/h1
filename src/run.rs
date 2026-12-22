//! A battle plan in progress: its services, then its agent units.

use crate::mux::Mux;
use crate::plan::Plan;
use crate::probe;
use crate::services::{Services, State};
use serde_json::{Value, json};
use std::sync::Arc;

/// The result of a check that ran off the daemon thread.
pub enum Probed {
    Service { index: usize, pane: u64, ok: bool },
}

pub type ProbeSink = Arc<dyn Fn(Probed) + Send + Sync>;

pub struct Run {
    pub plan: Plan,
    pub services: Services,
    sink: ProbeSink,
}

impl Run {
    pub fn new(plan: Plan, sink: ProbeSink) -> Run {
        Run {
            services: Services::new(&plan),
            plan,
            sink,
        }
    }

    pub fn tick(&mut self, mux: &mut Mux) {
        let mut jobs = Vec::new();
        self.services.tick(mux, &mut jobs);
        for job in jobs {
            let sink = self.sink.clone();
            std::thread::spawn(move || {
                let ok = probe::run(&job.check, &job.cwd, &job.env, "");
                sink(Probed::Service {
                    index: job.service,
                    pane: job.pane,
                    ok,
                });
            });
        }
    }

    pub fn probed(&mut self, mux: &mut Mux, result: Probed) {
        match result {
            Probed::Service { index, pane, ok } => self.services.probed(mux, index, pane, ok),
        }
    }

    /// Anything still running or still to run.
    pub fn active(&self) -> bool {
        self.services.list.iter().any(|s| s.state != State::Failed)
    }

    pub fn status(&self) -> Value {
        let order: Vec<&str> = self
            .plan
            .productions
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        let kia: u32 = self.services.list.iter().map(|s| s.restarts).sum();
        json!({
            "file": self.plan.file,
            "order": order,
            "services": self.services.list,
            "units": [],
            "houses": [],
            "kia": kia,
        })
    }
}
