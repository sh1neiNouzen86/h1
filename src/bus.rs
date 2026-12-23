//! Numbered events in memory: one lock gives each the next number, and publishing never waits for a reader.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One numbered event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub at_ms: u64,
    pub kind: String,
    pub pane: String,
    pub detail: String,
}

/// How many recent events are kept.
pub const KEPT: usize = 4096;

/// Events after a given number, plus whether some were already dropped.
#[derive(Debug, Clone, Serialize)]
pub struct Page {
    pub events: Vec<Event>,
    pub last: u64,
    pub truncated: bool,
}

/// In-memory numbered event bus.
#[derive(Default)]
pub struct Bus {
    state: Mutex<State>,
    changed: Condvar,
    secrets: Mutex<Vec<String>>,
}

#[derive(Default)]
struct State {
    ring: VecDeque<Event>,
    last: u64,
    saved: HashMap<String, u64>,
    sink: Option<Sender<crate::outbox::Msg>>,
}

impl Bus {
    pub fn hide(&self, secrets: Vec<String>) {
        let mut hidden = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
        for secret in secrets {
            if !hidden.contains(&secret) {
                hidden.push(secret);
            }
        }
    }

    pub fn hidden(&self) -> Vec<String> {
        self.secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn attach(&self, sink: Sender<crate::outbox::Msg>) {
        self.lock().sink = Some(sink);
    }

    pub fn resume_from(&self, last: u64, events: Vec<Event>) {
        let mut state = self.lock();
        state.last = last;
        state.ring = events.into();
        while state.ring.len() > KEPT {
            state.ring.pop_front();
        }
    }

    pub fn publish(&self, kind: &str, pane: &str, detail: impl Into<String>) -> u64 {
        let seq = {
            let mut state = self.lock();
            state.last += 1;
            let seq = state.last;
            let at_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
                .unwrap_or(0);
            let event = Event {
                seq,
                at_ms,
                kind: kind.to_owned(),
                pane: pane.to_owned(),
                detail: detail.into(),
            };
            if let Some(sink) = &state.sink {
                let _ = sink.send(crate::outbox::Msg::Event(event.clone()));
            }
            state.ring.push_back(event);
            while state.ring.len() > KEPT {
                state.ring.pop_front();
            }
            seq
        };
        self.changed.notify_all();
        seq
    }

    /// Publish and wait until the outbox has it on disk. None: it is not known
    /// to be there, because the disk failed or took over five seconds.
    pub fn publish_synced(&self, kind: &str, pane: &str, detail: impl Into<String>) -> Option<u64> {
        let seq = self.publish(kind, pane, detail);
        let Some(sink) = self.lock().sink.clone() else {
            return Some(seq);
        };
        let (tx, rx) = std::sync::mpsc::channel();
        sink.send(crate::outbox::Msg::Sync(tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(5)).ok()?;
        Some(seq)
    }

    pub fn since(&self, n: u64) -> Page {
        page(&self.lock(), n)
    }

    pub fn wait(&self, n: u64, limit: Duration) -> Page {
        let state = self.lock();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, limit, |s| s.last == n)
            .unwrap_or_else(|e| e.into_inner());
        page(&state, n)
    }

    pub fn save(&self, name: &str, n: u64) {
        let mut state = self.lock();
        let place = state.saved.entry(name.to_owned()).or_insert(n);
        *place = (*place).max(n);
    }

    pub fn saved(&self, name: &str) -> Option<u64> {
        self.lock().saved.get(name).copied()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn page(state: &State, n: u64) -> Page {
    if n > state.last {
        return Page {
            events: state.ring.iter().cloned().collect(),
            last: state.last,
            truncated: true,
        };
    }
    let truncated = state
        .ring
        .front()
        .is_some_and(|oldest| oldest.seq > n.saturating_add(1));
    Page {
        events: state
            .ring
            .iter()
            .filter(|event| event.seq > n)
            .cloned()
            .collect(),
        last: state.last,
        truncated,
    }
}
