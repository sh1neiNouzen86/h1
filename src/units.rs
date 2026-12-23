//! Layer 5, agent spawn: units take house slots, work, and are replaced until
//! their production is done.

use crate::bp;
use crate::engine::{self, Houses, Limits, Seen, Slot, Verdict};
use crate::health;
use crate::mux::{Mux, SpawnSpec, Tag};
use crate::plan::{Agent, Check, Kind, Plan};
use crate::services::Services;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const DONE_EVERY: Duration = Duration::from_secs(2);
const HEALTH_EVERY: Duration = Duration::from_secs(5);
/// Extra lives for deaths that were the provider's fault.
const HOUSE_DEATHS: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Waiting,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Unit {
    pub name: String,
    pub production: String,
    pub index: u32,
    pub state: State,
    pub house: String,
    pub attempt: u32,
    pub pane: Option<u64>,
    pub tokens: Option<u64>,
    pub note: String,
    pub doing: String,
    #[serde(skip)]
    trouble: Option<String>,
    #[serde(skip)]
    reported: bool,
    #[serde(skip)]
    at: usize,
    #[serde(skip)]
    house_deaths: u32,
    #[serde(skip)]
    compacted: bool,
    /// The done check passed, or the unit said so and there is no check.
    #[serde(skip)]
    done: bool,
    /// Checked before the first spawn.
    #[serde(skip)]
    checked: bool,
    #[serde(skip)]
    probing: bool,
    /// The check was run once more after the process left.
    #[serde(skip)]
    last_look: bool,
    #[serde(skip)]
    next_done: Instant,
    #[serde(skip)]
    asked_done: Instant,
    #[serde(skip)]
    next_health: Instant,
    /// Tool calls that were running when h1 died; outcome unknown.
    #[serde(skip)]
    unsure: Vec<String>,
}

/// A check to run off the daemon thread.
pub enum Job {
    Done {
        unit: usize,
        check: Check,
        cwd: PathBuf,
    },
    House {
        name: String,
        check: Check,
    },
}

pub struct Units {
    pub list: Vec<Unit>,
    pub endpoint: Option<std::sync::Arc<crate::endpoint::Endpoint>>,
    pub houses: Houses,
    pub kia: u32,
    /// Where each unit keeps its session.
    dir: PathBuf,
    house_probes: Vec<(String, Instant, bool)>,
    next_spawn: Instant,
    complete: bool,
}

fn is_pi(argv: &[String]) -> bool {
    argv.first()
        .and_then(|p| Path::new(p).file_name())
        .is_some_and(|n| n == "pi")
}

fn agent(plan: &Plan, at: usize) -> Option<&Agent> {
    match &plan.productions[at].kind {
        Kind::Agent(a) => Some(a),
        Kind::Service(_) => None,
    }
}

impl Units {
    pub fn new(plan: &Plan, dir: PathBuf) -> Units {
        let now = Instant::now();
        let mut list = Vec::new();
        for (at, p) in plan.productions.iter().enumerate() {
            let Some(a) = agent(plan, at) else { continue };
            for index in 1..=a.units {
                list.push(Unit {
                    name: format!("{}-{index}", p.name),
                    production: p.name.clone(),
                    index,
                    state: State::Waiting,
                    house: String::new(),
                    attempt: 0,
                    pane: None,
                    tokens: None,
                    note: String::new(),
                    doing: String::new(),
                    trouble: None,
                    reported: false,
                    at,
                    house_deaths: 0,
                    compacted: false,
                    done: false,
                    checked: a.done.is_none(),
                    probing: false,
                    last_look: false,
                    next_done: now,
                    asked_done: now,
                    next_health: now,
                    unsure: Vec::new(),
                });
            }
        }
        let houses = plan
            .houses
            .iter()
            .map(|h| Slot {
                name: h.name.clone(),
                slots: h.slots,
                busy: 0,
                down_until: None,
                ready: h.probe.is_none(),
            })
            .collect();
        Units {
            list,
            endpoint: None,
            houses: Houses(houses),
            kia: 0,
            dir,
            house_probes: Vec::new(),
            next_spawn: now,
            complete: false,
        }
    }

    /// Record tool calls left unsure by a dead daemon on their units.
    pub fn unsure(&mut self, calls: &[(String, u64, String)]) {
        for (name, _, tool) in calls {
            if let Some(u) = self.list.iter_mut().find(|u| &u.name == name) {
                u.unsure.push(tool.clone());
            }
        }
    }

    pub fn done_names(&self) -> Vec<String> {
        self.list
            .iter()
            .filter(|u| u.state == State::Done)
            .map(|u| u.name.clone())
            .collect()
    }

    /// A unit says what it is doing; only a change is worth an event.
    pub fn report(&mut self, mux: &mut Mux, body: &Value) {
        let Some(name) = body["unit"].as_str() else {
            return;
        };
        let Some(u) = self
            .list
            .iter_mut()
            .find(|u| u.name == name && u.state == State::Running)
        else {
            return;
        };
        let kind = body["kind"].as_str().unwrap_or_default();
        // One short line at most: an error's full text stays off the bus.
        let line = body["text"].as_str().unwrap_or_default().lines().next();
        let text: String = line.unwrap_or_default().chars().take(120).collect();
        let (changed, detail) = match kind {
            "working" => (
                std::mem::replace(&mut u.doing, kind.into()) != kind,
                String::new(),
            ),
            "idle" => {
                let doing = if text.is_empty() {
                    kind.into()
                } else {
                    format!("idle: {text}")
                };
                (
                    std::mem::replace(&mut u.doing, doing.clone()) != doing,
                    text,
                )
            }
            "tokens" => match body["tokens"].as_u64() {
                Some(n) => {
                    let changed = u.tokens != Some(n) || !u.reported;
                    u.tokens = Some(n);
                    u.reported = true;
                    (changed, n.to_string())
                }
                None => return,
            },
            "trouble" => {
                let changed = u.trouble.as_deref() != Some(&text) || u.doing != kind;
                u.trouble = Some(text.clone());
                u.doing = kind.into();
                (changed, text)
            }
            "compacted" => (true, text),
            _ => return,
        };
        if changed {
            mux.event(kind, &u.name, detail);
        }
    }

    /// Units already won before the daemon was restarted.
    pub fn restore(&mut self, done: &[String]) {
        for u in self.list.iter_mut().filter(|u| done.contains(&u.name)) {
            u.state = State::Done;
            u.note = "done before the restart".into();
        }
    }

    pub fn finished(&self) -> bool {
        self.list
            .iter()
            .all(|u| matches!(u.state, State::Done | State::Failed))
    }

    /// Whether every production this one waits for is in place.
    fn open(&self, plan: &Plan, at: usize, services: &Services) -> bool {
        plan.productions[at].after.iter().all(|dep| {
            let mut units = self.list.iter().filter(|u| &u.production == dep).peekable();
            if units.peek().is_some() {
                units.all(|u| u.state == State::Done)
            } else {
                services.is_healthy(dep)
            }
        })
    }

    fn brief(&self, plan: &Plan, u: &Unit, a: &Agent, cwd: &Path) -> String {
        let own = |text: &str| {
            bp::expand(text, |name| match name {
                "unit" => Some(u.name.clone()),
                "index" => Some(u.index.to_string()),
                "units" => Some(a.units.to_string()),
                _ => None,
            })
        };
        let done = match &a.done {
            Some(Check::File(f)) => format!("the file {} exists", own(&f.display().to_string())),
            Some(Check::Cmd(c)) => format!("`{}` exits 0", own(c)),
            _ => "the objective is complete".into(),
        };
        let mut text = format!(
            "{}\n\n---\nYou are unit {} ({} of {}) in production \"{}\", hosted by h1.\n\
             Scope: {}\nWork in: {}\nDone means: {done}.\n\
             When you have finished, run this in a shell: h1 done\n\
             Tools on this host: {}\n{}",
            own(&a.brief),
            u.name,
            u.index,
            a.units,
            u.production,
            plan.scope.display(),
            cwd.display(),
            plan.tools,
            plan.briefing
        );
        if u.attempt > 1 {
            text.push_str(&format!(
                "\nA unit at this post before you was lost ({}). Check what is already in the \
                 folder before you redo anything.",
                u.note
            ));
        }
        if !u.unsure.is_empty() {
            text.push_str(&format!(
                "\nH1 died while these tool calls were running, so nobody knows whether they happened: {}. Check before you do any of them again.",
                u.unsure.join(", ")
            ));
        }
        text
    }

    fn spawn(&mut self, plan: &Plan, mux: &mut Mux, i: usize, house: String) {
        let u = &mut self.list[i];
        u.attempt += 1;
        u.compacted = false;
        u.last_look = false;
        u.tokens = None;
        u.doing = String::new();
        u.trouble = None;
        u.reported = false;
        u.house = house.clone();
        let u = &self.list[i];
        let p = &plan.productions[u.at];
        let (Some(a), Some(h)) = (
            agent(plan, u.at),
            plan.houses.iter().find(|h| h.name == house),
        ) else {
            return;
        };
        let endpoint = self.endpoint.clone().filter(|_| !p.mcp.is_empty());
        if let Some(endpoint) = &endpoint {
            endpoint.drop_unit(&u.name);
        }
        let unit_dir = self.dir.join(format!("{}.{}", u.name, u.attempt));
        let _ = std::fs::create_dir_all(&unit_dir);
        let fill = |text: &str| {
            bp::expand(text, |name| match name {
                "unit" => Some(u.name.clone()),
                "index" => Some(u.index.to_string()),
                "unit_dir" => Some(unit_dir.display().to_string()),
                _ => None,
            })
        };
        let mut argv: Vec<String> = h.run.iter().map(|s| fill(s)).collect();
        let pi = is_pi(&argv);
        if pi {
            let ext = self.dir.join("pi_unit.ts");
            let _ = std::fs::write(&ext, include_str!("pi_unit.ts"));
            argv.extend(["-e".into(), ext.display().to_string()]);
        }
        if argv
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .is_some_and(|name| name == "codex")
            && let Some(endpoint) = &endpoint
        {
            let url = endpoint.url();
            for name in &p.mcp {
                argv.extend([
                    "-c".into(),
                    format!("mcp_servers.{name}.url=\"{url}/{name}\""),
                    "-c".into(),
                    format!("mcp_servers.{name}.bearer_token_env_var=\"H1_MCP_TOKEN\""),
                ]);
            }
        }
        let mut brief = self.brief(plan, u, a, &p.cwd);
        for value in &plan.secrets {
            brief = brief.replace(value, "<secret>");
        }
        let _ = std::fs::write(unit_dir.join("brief"), &brief);
        argv.push(brief);

        let mut env = plan.env.clone();
        env.extend(p.env.clone());
        env.extend(h.env.iter().map(|(k, v)| (k.clone(), fill(v))));
        env.insert("H1_SCOPE".into(), plan.scope.display().to_string());
        env.insert("H1_UNIT".into(), u.name.clone());
        env.insert("H1_PRODUCTION".into(), u.production.clone());
        env.insert("H1_UNIT_DIR".into(), unit_dir.display().to_string());
        if let Some(endpoint) = &self.endpoint {
            env.insert("H1_UNIT_URL".into(), endpoint.unit_url());
            env.insert("H1_UNIT_TOKEN".into(), endpoint.token(&u.name, &p.mcp));
        }
        if let Some(endpoint) = &endpoint {
            env.insert("H1_MCP_URL".into(), endpoint.url());
            env.insert("H1_MCP".into(), p.mcp.join(","));
            env.insert("H1_MCP_TOKEN".into(), endpoint.token(&u.name, &p.mcp));
        }
        // So the unit finds `h1 done`.
        if let Ok(exe) = std::env::current_exe()
            && let Some(bin) = exe.parent()
        {
            let path = env.get("PATH").cloned().unwrap_or_default();
            env.insert("PATH".into(), format!("{}:{path}", bin.display()));
        }
        let spawned = mux.spawn(SpawnSpec {
            name: u.name.clone(),
            argv,
            cwd: p.cwd.clone(),
            env,
            cols: 110,
            rows: 30,
            tag: Tag {
                kind: "agent".into(),
                production: u.production.clone(),
                index: u.index as usize,
                generation: u.attempt,
                house: house.clone(),
            },
        });
        match spawned {
            Ok(id) => {
                let u = &mut self.list[i];
                u.pane = Some(id);
                u.state = State::Running;
            }
            Err(e) => self.lose(plan, mux, i, &e, true),
        }
    }

    /// Take a running unit off the field and line up its replacement.
    fn lose(&mut self, plan: &Plan, mux: &mut Mux, i: usize, why: &str, house_fault: bool) {
        let u = &mut self.list[i];
        if let Some(id) = u.pane.take() {
            let note = format!("KIA: {why}");
            mux.kill(id, &note);
            if let Some(pane) = mux.get_mut(id) {
                pane.note = note;
                pane.rev += 1;
            }
        }
        self.houses.release(&u.house);
        self.kia += 1;
        u.note = why.to_owned();
        u.house_deaths += u32::from(house_fault);
        let Some(a) = agent(plan, u.at) else { return };
        // It may have finished just before it died: look before replacing it.
        u.checked = a.done.is_none();
        let own_deaths = u.attempt.saturating_sub(u.house_deaths);
        if let Some(endpoint) = &self.endpoint {
            endpoint.drop_unit(&u.name);
        }
        if own_deaths > a.respawn || u.house_deaths > HOUSE_DEATHS {
            u.state = State::Failed;
            let text = format!("{why}; gave up after {} tries", u.attempt);
            mux.event("failed", &u.name, text);
        } else {
            u.state = State::Waiting;
            mux.event("kia", &u.name, why);
        }
    }

    fn win(&mut self, mux: &mut Mux, i: usize, why: &str) {
        let u = &mut self.list[i];
        if let Some(id) = u.pane {
            let note = format!("done: {why}");
            mux.kill(id, &note);
            if let Some(pane) = mux.get_mut(id) {
                pane.note = note;
                pane.rev += 1;
            }
            self.houses.release(&u.house);
        }
        u.state = State::Done;
        if let Some(endpoint) = &self.endpoint {
            endpoint.drop_unit(&u.name);
        }
        u.note = why.to_owned();
        mux.event("done", &u.name, why);
    }

    /// `h1 done` from inside a unit. A declared check still has the last word.
    pub fn claim(&mut self, plan: &Plan, name: &str) -> Result<String, String> {
        let u = self
            .list
            .iter_mut()
            .find(|u| u.name == name && u.state == State::Running)
            .ok_or_else(|| format!("no running unit {name}"))?;
        match agent(plan, u.at).and_then(|a| a.done.as_ref()) {
            None => {
                u.done = true;
                Ok("done".into())
            }
            Some(_) => {
                u.next_done = Instant::now();
                Ok("noted; the plan's done check decides".into())
            }
        }
    }

    fn check_job(&self, plan: &Plan, i: usize) -> Option<Job> {
        let u = &self.list[i];
        let check = agent(plan, u.at)?.done.clone()?;
        let fill = |text: &str| {
            bp::expand(text, |name| match name {
                "unit" => Some(u.name.clone()),
                "index" => Some(u.index.to_string()),
                _ => None,
            })
        };
        let check = match check {
            Check::File(f) => Check::File(fill(&f.display().to_string()).into()),
            Check::Cmd(c) => Check::Cmd(fill(&c)),
            other => other,
        };
        Some(Job::Done {
            unit: i,
            check,
            cwd: plan.productions[u.at].cwd.clone(),
        })
    }

    fn probe_houses(&mut self, plan: &Plan, now: Instant, jobs: &mut Vec<Job>) {
        for h in &plan.houses {
            let Some(check) = &h.probe else { continue };
            let waiting = self.list.iter().any(|u| {
                u.state == State::Waiting
                    && agent(plan, u.at).is_some_and(|a| a.houses.contains(&h.name))
            });
            let at = self.house_probes.iter().position(|(n, ..)| n == &h.name);
            let due = at.is_none_or(|i| {
                let (_, next, busy) = &self.house_probes[i];
                !busy && now >= *next
            });
            if !waiting || !due {
                continue;
            }
            let entry = (h.name.clone(), now, true);
            match at {
                Some(i) => self.house_probes[i] = entry,
                None => self.house_probes.push(entry),
            }
            jobs.push(Job::House {
                name: h.name.clone(),
                check: check.clone(),
            });
        }
    }

    pub fn house_probed(&mut self, plan: &Plan, mux: &mut Mux, name: &str, ok: bool) {
        let cooldown = plan
            .houses
            .iter()
            .find(|h| h.name == name)
            .map_or(120, |h| h.cooldown_s);
        let now = Instant::now();
        if let Some(entry) = self.house_probes.iter_mut().find(|(n, ..)| n == name) {
            entry.1 = now + Duration::from_secs(cooldown);
            entry.2 = false;
        }
        let Some(slot) = self.houses.get(name) else {
            return;
        };
        let was_down = Houses::is_down(slot, now);
        if ok {
            // A probe only shows the address answers: a rest still runs out.
            slot.ready = true;
        } else {
            slot.ready = false;
            slot.down_until = Some(now + Duration::from_secs(cooldown));
            if !was_down {
                mux.event(
                    "house",
                    name,
                    format!("down: probe failed, retry in {cooldown}s"),
                );
            }
        }
    }

    pub fn done_probed(&mut self, unit: usize, ok: bool) {
        let Some(u) = self.list.get_mut(unit) else {
            return;
        };
        u.probing = false;
        u.next_done = Instant::now() + DONE_EVERY + u.asked_done.elapsed() * 2;
        if !u.checked {
            u.checked = true;
            if ok {
                u.done = true;
            }
        } else if ok && u.state == State::Running {
            u.done = true;
        }
    }

    pub fn tick(&mut self, plan: &Plan, mux: &mut Mux, services: &Services, jobs: &mut Vec<Job>) {
        let now = Instant::now();
        self.probe_houses(plan, now, jobs);
        for i in 0..self.list.len() {
            let u = &self.list[i];
            let (at, state) = (u.at, u.state);
            let Some(a) = agent(plan, at) else { continue };
            match state {
                State::Waiting => {
                    if self.list[i].done {
                        self.win(mux, i, "already done: its check passes");
                        continue;
                    }
                    // Services are healthy before any agent spawns.
                    if !services.all_healthy() || !self.open(plan, at, services) {
                        continue;
                    }
                    if !self.list[i].checked {
                        if !self.list[i].probing
                            && let Some(job) = self.check_job(plan, i)
                        {
                            self.list[i].probing = true;
                            self.list[i].asked_done = now;
                            jobs.push(job);
                        }
                        continue;
                    }
                    if now < self.next_spawn {
                        continue;
                    }
                    let Some(house) = self.houses.take(&a.houses, now) else {
                        continue;
                    };
                    self.next_spawn = now + Duration::from_millis(plan.spawn_every_ms);
                    self.spawn(plan, mux, i, house);
                }
                State::Running => self.watch(plan, mux, i, jobs, now),
                State::Done | State::Failed => {}
            }
        }
        if !self.complete && !self.list.is_empty() && self.finished() {
            self.complete = true;
            let done = self.list.iter().filter(|u| u.state == State::Done).count();
            let failed = self.list.len() - done;
            mux.event(
                "complete",
                "",
                format!("{done} done, {failed} failed, {} KIA", self.kia),
            );
        }
    }

    fn watch(&mut self, plan: &Plan, mux: &mut Mux, i: usize, jobs: &mut Vec<Job>, now: Instant) {
        let u = &mut self.list[i];
        let Some(a) = agent(plan, u.at) else { return };
        let Some(house) = plan.houses.iter().find(|h| h.name == u.house) else {
            return;
        };
        if now >= u.next_done && !u.probing && a.done.is_some() {
            u.probing = true;
            u.asked_done = now;
            if let Some(job) = self.check_job(plan, i) {
                jobs.push(job);
            }
        }
        let u = &mut self.list[i];
        if now >= u.next_health && a.budget.is_some() && !u.reported {
            u.next_health = now + HEALTH_EVERY;
            let dir = self.dir.join(format!("{}.{}", u.name, u.attempt));
            u.tokens = health::tokens(&dir);
        }
        let Some(pane) = u.pane.and_then(|id| mux.get_mut(id)) else {
            self.lose(plan, mux, i, "terminal vanished", false);
            return;
        };
        // It left: let the done check have the last word before calling it KIA.
        if !pane.alive() && !u.done && a.done.is_some() && !(u.last_look && !u.probing) {
            if !u.probing {
                u.last_look = true;
                u.probing = true;
                u.asked_done = now;
                if let Some(job) = self.check_job(plan, i) {
                    jobs.push(job);
                }
            }
            return;
        }
        // pi units say themselves when the provider failed them. Other programs
        // are read off a still screen, near its end.
        let reported = u.trouble.clone();
        let shown = (pane.alive() && pane.quiet() >= Duration::from_secs(10))
            .then(|| {
                let text = pane.text().to_lowercase();
                let tail: Vec<&str> = text.lines().rev().take(8).collect();
                house
                    .fail
                    .iter()
                    .find(|f| tail.iter().any(|l| l.contains(&f.to_lowercase())))
                    .map(String::as_str)
            })
            .flatten();
        let trouble = reported.as_deref().or(shown);
        let verdict = engine::decide(
            &Seen {
                done: u.done,
                exit: pane.exit,
                killed: pane.note.strip_prefix("KIA: "),
                age: pane.started.elapsed(),
                quiet: pane.quiet(),
                tokens: u.tokens,
                compacted: u.compacted,
                trouble,
            },
            &Limits {
                stall: Duration::from_secs(a.stall_s),
                budget: a.budget,
            },
        );
        match verdict {
            Verdict::Keep => {}
            Verdict::Done => self.win(mux, i, "objective met"),
            Verdict::Compact => {
                let used = u.tokens.unwrap_or(0);
                if is_pi(&house.run) {
                    // The extension compacts at the next turn boundary.
                    u.compacted = true;
                    mux.event(
                        "compact",
                        &u.name,
                        format!("{used} tokens of {}", a.budget.unwrap_or(0)),
                    );
                } else if pane.quiet() >= Duration::from_secs(5)
                    && let Some(command) = &house.compact
                {
                    u.compacted = true;
                    let name = u.name.clone();
                    let _ = mux.send(&name, command.as_bytes());
                    let _ = mux.send(&name, b"\r");
                    mux.event(
                        "compact",
                        &name,
                        format!("{} tokens", u.tokens.unwrap_or(0)),
                    );
                }
            }
            Verdict::Kia(why) => self.lose(plan, mux, i, &why, false),
            Verdict::HouseDown(why) => {
                let name = u.house.clone();
                let until = now + Duration::from_secs(house.cooldown_s);
                self.houses.rest(&name, until);
                if house.probe.is_some() {
                    if let Some(slot) = self.houses.get(&name) {
                        slot.ready = false;
                    }
                    // Probe again once the rest is over, not before.
                    if let Some(entry) = self.house_probes.iter_mut().find(|(n, ..)| n == &name) {
                        entry.1 = until;
                    }
                }
                mux.event("house", &name, format!("down: {why}"));
                self.lose(plan, mux, i, &why, true);
            }
        }
    }
}
