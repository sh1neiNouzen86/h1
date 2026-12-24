use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::mpsc::Sender;

use serde_json::{Value, json};

use crate::acp::{Agent, Out};
use crate::mux::{Mux, Tag};

pub struct Start<'a> {
    pub house: &'a str,
    pub argv: &'a [String],
    pub sessions: u32,
    pub env: &'a crate::env::Vars,
    pub root: &'a Path,
    pub unit: &'a str,
    pub attempt: u32,
    pub cwd: &'a Path,
    pub mcp: Vec<Value>,
    pub brief: String,
    pub allow: Vec<String>,
    pub tag: Tag,
}

struct Owner {
    unit: String,
    pane: u64,
    house: String,
    shown: HashMap<String, String>,
    /// The turn ended. The session stays open until it is closed, but
    /// only one prompt is ever sent, so a tool update arriving now is
    /// late: reporting it would close a tool twice or count a finished
    /// tool as running again with no later turn end to clear it.
    ended: bool,
    /// MCP servers the plan gives this unit, without H1's own.
    servers: Vec<String>,
}

/// The report a tool-call update becomes. ACP statuses are pending,
/// in_progress, completed and failed; anything not finished (including
/// no status yet) may still be running, so it feeds the same tool signal
/// pi units send, and stall/hang checks wait for the tool instead.
fn tool_report(unit: &str, id: &str, status: &str) -> Value {
    if id.is_empty() {
        return json!({ "unit": unit, "kind": "working" });
    }
    let kind = match status {
        "completed" | "failed" => "tool_done",
        _ => "tool",
    };
    json!({ "unit": unit, "kind": kind, "text": id })
}

/// Reports closing every tool still open when a turn or session ends.
/// A lost ACP tool_done must not leave the unit counting as tool-running
/// until the tool limit.
fn close_tools(entry: &mut Owner) -> Vec<(String, Value)> {
    let unit = entry.unit.clone();
    let mut open: Vec<String> = entry
        .shown
        .drain()
        .filter(|(id, status)| {
            !id.is_empty() && status.as_str() != "completed" && status.as_str() != "failed"
        })
        .map(|(id, _)| id)
        .collect();
    open.sort();
    open.into_iter()
        .map(|id| {
            let report = tool_report(&unit, &id, "completed");
            (unit.clone(), report)
        })
        .collect()
}

pub struct Agents {
    tx: Sender<(String, Out)>,
    houses: BTreeMap<String, Vec<Agent>>,
    owners: HashMap<String, Owner>,
}

impl Agents {
    pub fn new(tx: Sender<(String, Out)>) -> Self {
        Self {
            tx,
            houses: BTreeMap::new(),
            owners: HashMap::new(),
        }
    }

    pub fn start(&mut self, mux: &mut Mux, s: Start<'_>) -> Result<u64, String> {
        let owner = format!("{}.{}", s.unit, s.attempt);
        let agents = self.houses.entry(s.house.to_owned()).or_default();
        agents.retain(Agent::alive);
        let found = agents
            .iter()
            .position(|agent| agent.sessions() < s.sessions as usize);
        let (index, fresh) = match found {
            Some(index) => (index, false),
            None => {
                let agent = Agent::start(s.argv, s.env, s.root, self.tx.clone())?;
                agents.push(agent);
                (agents.len() - 1, true)
            }
        };
        let pane = match mux.open(s.unit, s.tag, 110, 30) {
            Ok(pane) => pane,
            Err(error) => {
                if fresh {
                    agents.pop();
                }
                return Err(error);
            }
        };
        mux.feed(pane, &s.brief);
        mux.feed(pane, "\n");
        let servers = s
            .mcp
            .iter()
            .filter_map(|server| server["name"].as_str())
            .filter(|name| *name != "h1")
            .map(str::to_owned)
            .collect();
        agents[index].open(owner.clone(), s.cwd, s.mcp, s.brief, s.allow);
        self.owners.insert(
            owner,
            Owner {
                unit: s.unit.to_owned(),
                pane,
                house: s.house.to_owned(),
                shown: HashMap::new(),
                ended: false,
                servers,
            },
        );
        Ok(pane)
    }

    pub fn handle(&mut self, mux: &mut Mux, owner: &str, out: Out) -> Vec<(String, Value)> {
        match out {
            Out::Session(_) => Vec::new(),
            Out::Text(text) => {
                if let Some(entry) = self.owners.get(owner) {
                    mux.feed(entry.pane, &text);
                }
                Vec::new()
            }
            Out::Tool {
                id,
                title,
                kind,
                status,
            } => {
                let Some(entry) = self.owners.get_mut(owner) else {
                    return Vec::new();
                };
                if entry.ended {
                    return Vec::new();
                }
                let unit = entry.unit.clone();
                // Same status again is progress noise, not a new signal:
                // reporting it would reset the heard clock, and a tool
                // could run past its limit on updates alone.
                if entry.shown.get(&id) == Some(&status) {
                    return Vec::new();
                }
                let mut report = tool_report(&unit, &id, &status);
                // The kind is one of a few fixed words and names what a
                // version was taken after. The title is never passed on: it
                // can hold paths and commands.
                if report["kind"] == "tool_done" && !kind.is_empty() {
                    report["tool"] = json!(kind);
                }
                mux.feed(entry.pane, &format!("\n> {title} [{status}]\n"));
                entry.shown.insert(id, status);
                vec![(unit, report)]
            }
            Out::Tokens(tokens) => {
                let Some(entry) = self.owners.get(owner) else {
                    return Vec::new();
                };
                vec![(
                    entry.unit.clone(),
                    json!({
                        "unit": entry.unit.clone(),
                        "kind": "tokens",
                        "tokens": tokens,
                    }),
                )]
            }
            Out::Ended(Ok(_)) => {
                let Some(entry) = self.owners.get_mut(owner) else {
                    return Vec::new();
                };
                mux.feed(entry.pane, "\n");
                entry.ended = true;
                let unit = entry.unit.clone();
                let mut reports = close_tools(entry);
                reports.push((unit.clone(), json!({ "unit": unit, "kind": "idle" })));
                reports
            }
            Out::Ended(Err(error)) => {
                let Some(entry) = self.owners.get_mut(owner) else {
                    return Vec::new();
                };
                entry.ended = true;
                let unit = entry.unit.clone();
                let mut reports = close_tools(entry);
                reports.push((
                    unit.clone(),
                    json!({ "unit": unit, "kind": "trouble", "text": error }),
                ));
                reports
            }
            Out::Closed => {
                let Some(mut entry) = self.owners.remove(owner) else {
                    return Vec::new();
                };
                mux.finish(entry.pane, 0);
                close_tools(&mut entry)
            }
            Out::Gone => {
                let Some(mut entry) = self.owners.remove(owner) else {
                    return Vec::new();
                };
                mux.finish(entry.pane, 1);
                close_tools(&mut entry)
            }
        }
    }

    /// The unit behind a session, and its MCP servers.
    pub fn unit_of(&self, owner: &str) -> Option<(&str, &[String])> {
        let entry = self.owners.get(owner)?;
        Some((&entry.unit, &entry.servers))
    }

    /// End this unit's session. Its pane ends at once, so that a replacement
    /// can take the name; the agent has 10 seconds to close the session.
    pub fn end(&mut self, mux: &mut Mux, unit: &str) {
        let owners: Vec<String> = self
            .owners
            .iter()
            .filter(|(_, entry)| entry.unit == unit)
            .map(|(owner, _)| owner.clone())
            .collect();
        for owner in owners {
            let Some(entry) = self.owners.remove(&owner) else {
                continue;
            };
            for agent in self.houses.get(&entry.house).into_iter().flatten() {
                agent.cancel(&owner);
            }
            mux.finish(entry.pane, 0);
        }
    }

    /// End sessions whose pane was told to stop (`h1 kill`, `h1 down`), and
    /// kill agents that do not close one.
    pub fn tick(&mut self, mux: &mut Mux) {
        let asked: Vec<String> = self
            .owners
            .values()
            .filter(|e| mux.get(e.pane).is_some_and(|p| p.asked_to_end()))
            .map(|e| e.unit.clone())
            .collect();
        for unit in asked {
            self.end(mux, &unit);
        }
        for agent in self.houses.values().flatten() {
            agent.tick();
        }
    }

    pub fn pids(&self) -> Vec<u32> {
        self.houses
            .values()
            .flat_map(|agents| agents.iter().map(|agent| agent.pid()))
            .collect()
    }
}
