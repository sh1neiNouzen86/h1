//! Layer 3: services. Started in dependency order, watched with a health check,
//! restarted with a growing pause and a cap.

use crate::env::Vars;
use crate::mux::{Mux, SpawnSpec, Tag};
use crate::plan::{Check, Kind, Plan, Service as Spec};
use crate::probe;
use serde::Serialize;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Failed checks in a row before a healthy service is restarted.
/// This long healthy, and past restarts are forgiven.
pub(crate) const CALM: Duration = Duration::from_secs(60);
const STRIKES: u32 = 3;
const STEADY: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Waiting,
    Starting,
    Healthy,
    Unhealthy,
    Restarting,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Service {
    pub name: String,
    pub state: State,
    pub pane: Option<u64>,
    pub restarts: u32,
    /// Restarts since it last stayed healthy; the cap counts these.
    #[serde(skip)]
    recent: u32,
    #[serde(skip)]
    healthy_since: Option<Instant>,
    pub note: String,
    #[serde(skip)]
    after: Vec<String>,
    #[serde(skip)]
    cwd: PathBuf,
    #[serde(skip)]
    env: Vars,
    #[serde(skip)]
    spec: Spec,
    #[serde(skip)]
    strikes: u32,
    #[serde(skip)]
    since: Instant,
    #[serde(skip)]
    next: Instant,
    #[serde(skip)]
    probing: bool,
}

/// A check to run off the daemon thread.
pub struct Job {
    pub service: usize,
    pub pane: u64,
    pub check: Check,
    pub cwd: PathBuf,
    pub env: Vars,
}

#[derive(Default)]
pub struct Services {
    /// How long healthy forgives past restarts.
    pub calm: Duration,
    pub list: Vec<Service>,
}

impl Services {
    pub fn new(plan: &Plan) -> Services {
        let now = Instant::now();
        let list = plan
            .productions
            .iter()
            .filter_map(|p| {
                let Kind::Service(spec) = &p.kind else {
                    return None;
                };
                let mut env = plan.env_for(&p.secrets);
                env.extend(p.env.clone());
                Some(Service {
                    name: p.name.clone(),
                    state: State::Waiting,
                    pane: None,
                    restarts: 0,
                    recent: 0,
                    healthy_since: None,
                    note: String::new(),
                    after: p.after.clone(),
                    cwd: p.cwd.clone(),
                    env,
                    spec: spec.clone(),
                    strikes: 0,
                    since: now,
                    next: now,
                    probing: false,
                })
            })
            .collect();
        Services { calm: CALM, list }
    }

    /// Agents may only spawn while this holds.
    pub fn all_healthy(&self) -> bool {
        self.list.iter().all(|s| s.state == State::Healthy)
    }

    /// First service not healthy yet, for a waiting unit's note.
    pub fn first_unhealthy(&self) -> Option<&str> {
        self.list
            .iter()
            .find(|s| s.state != State::Healthy)
            .map(|s| s.name.as_str())
    }

    pub fn is_healthy(&self, name: &str) -> bool {
        self.list
            .iter()
            .any(|s| s.name == name && s.state == State::Healthy)
    }

    /// The pane is gone or has to go: try again later, or give up.
    fn fail(s: &mut Service, mux: &mut Mux, why: &str) {
        if let Some(id) = s.pane {
            mux.kill(id, &format!("KIA: {why}"));
            if let Some(pane) = mux.get_mut(id)
                && pane.note.is_empty()
            {
                pane.note = format!("KIA: {why}");
                pane.rev += 1;
            }
        }
        s.note = why.to_owned();
        s.strikes = 0;
        s.probing = false;
        s.healthy_since = None;
        if s.recent >= s.spec.restart {
            s.state = State::Failed;
            mux.event(
                "failed",
                &s.name,
                format!("{why}; gave up after {} restarts", s.recent),
            );
        } else {
            s.restarts += 1;
            s.recent += 1;
            s.state = State::Restarting;
            s.next = Instant::now() + Duration::from_secs(1 << (s.recent - 1).min(4));
            mux.event(
                "restart",
                &s.name,
                format!("{why}; try {} of {}", s.recent, s.spec.restart),
            );
        }
    }

    fn start(s: &mut Service, mux: &mut Mux) {
        // Someone else on the port would pass the check in our place.
        if probe::listening(&s.spec.health) {
            let why = format!(
                "{} is already in use",
                probe::address(&s.spec.health).unwrap_or_default()
            );
            s.state = State::Failed;
            s.note = why.clone();
            mux.event("failed", &s.name, why);
            return;
        }
        let spawned = mux.spawn(SpawnSpec {
            name: s.name.clone(),
            argv: s.spec.run.clone(),
            cwd: s.cwd.clone(),
            env: s.env.clone(),
            cols: 100,
            rows: 24,
            tag: Tag {
                kind: "service".into(),
                production: s.name.clone(),
                generation: s.restarts,
                ..Tag::default()
            },
        });
        match spawned {
            Ok(id) => {
                s.pane = Some(id);
                s.state = State::Starting;
                s.since = Instant::now();
                s.next = s.since;
            }
            Err(e) => {
                s.pane = None;
                Services::fail(s, mux, &e);
            }
        }
    }

    fn healthy(s: &mut Service, mux: &mut Mux) {
        s.strikes = 0;
        if s.state != State::Healthy {
            s.state = State::Healthy;
            s.healthy_since = Some(Instant::now());
            s.note.clear();
            mux.event("healthy", &s.name, "");
        }
    }

    pub fn tick(&mut self, mux: &mut Mux, jobs: &mut Vec<Job>) {
        let now = Instant::now();
        for i in 0..self.list.len() {
            let ready = self.list[i].after.iter().all(|a| self.is_healthy(a));
            let s = &mut self.list[i];
            if s.state == State::Healthy
                && s.healthy_since.is_some_and(|t| t.elapsed() >= self.calm)
            {
                s.recent = 0;
            }
            match s.state {
                State::Waiting if ready => Services::start(s, mux),
                State::Restarting if ready && now >= s.next => Services::start(s, mux),
                State::Starting | State::Healthy | State::Unhealthy => {
                    let Some(id) = s.pane else { continue };
                    let Some(pane) = mux.get_mut(id) else {
                        Services::fail(s, mux, "terminal vanished");
                        continue;
                    };
                    if let Some(code) = pane.exit {
                        let why = match pane.note.strip_prefix("KIA: ") {
                            Some(by_hand) => by_hand.to_owned(),
                            None => format!("exited with code {code}"),
                        };
                        Services::fail(s, mux, &why);
                        continue;
                    }
                    if s.state == State::Starting
                        && now.duration_since(s.since) > Duration::from_secs(s.spec.timeout_s)
                    {
                        Services::fail(s, mux, "not healthy in time");
                        continue;
                    }
                    if now < s.next || s.probing {
                        continue;
                    }
                    let every = Duration::from_millis(s.spec.every_ms);
                    // Look often while it comes up.
                    s.next = now
                        + if s.state == State::Starting {
                            every.min(Duration::from_millis(250))
                        } else {
                            every
                        };
                    match &s.spec.health {
                        Check::None => {
                            if now.duration_since(s.since) >= STEADY {
                                Services::healthy(s, mux);
                            }
                        }
                        // A line seen once stays seen; it scrolls away later.
                        Check::Log(text) => {
                            if pane.text().contains(text.as_str()) {
                                Services::healthy(s, mux);
                            }
                        }
                        check => {
                            s.probing = true;
                            jobs.push(Job {
                                service: i,
                                pane: id,
                                check: check.clone(),
                                cwd: s.cwd.clone(),
                                env: s.env.clone(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn probed(&mut self, mux: &mut Mux, service: usize, pane: u64, ok: bool) {
        let Some(s) = self.list.get_mut(service) else {
            return;
        };
        if s.pane != Some(pane)
            || !matches!(s.state, State::Starting | State::Healthy | State::Unhealthy)
        {
            return;
        }
        s.probing = false;
        if ok {
            Services::healthy(s, mux);
        } else if s.state != State::Starting {
            s.strikes += 1;
            s.state = State::Unhealthy;
            if s.strikes >= STRIKES {
                Services::fail(s, mux, "health check failed");
            }
        }
    }
}
