//! Layer 5, the decisions. No clocks, files or processes in here: what was
//! observed goes in, one verdict comes out. No language model decides anything.

use std::time::{Duration, Instant};

/// A unit that dies sooner than this did not get going: blame the house.
const EARLY: Duration = Duration::from_secs(20);
/// Trouble text must have sat on a still screen this long.
const TROUBLE_QUIET: Duration = Duration::from_secs(15);
/// Only type into a unit that has paused.
const PAUSE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub stall: Duration,
    pub budget: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct Seen<'a> {
    pub done: bool,
    pub exit: Option<i32>,
    /// Why h1 or a person killed it, if they did.
    pub killed: Option<&'a str>,
    pub age: Duration,
    /// How long the screen has not changed.
    pub quiet: Duration,
    pub tokens: Option<u64>,
    pub compacted: bool,
    /// The house's failure text found on the screen.
    pub trouble: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Keep,
    Done,
    /// Half its health is gone: ask it to compact.
    Compact,
    /// Killed in action: replace it.
    Kia(String),
    /// The provider failed: rest the house and go to the next one.
    HouseDown(String),
}

pub fn decide(seen: &Seen, limits: &Limits) -> Verdict {
    if seen.done {
        return Verdict::Done;
    }
    if let Some(code) = seen.exit {
        return match seen.killed {
            Some(why) => Verdict::Kia(why.to_owned()),
            None if seen.age < EARLY && code != 0 => {
                Verdict::HouseDown(format!("died on start with code {code}"))
            }
            None => Verdict::Kia(format!("exited with code {code} before it was done")),
        };
    }
    if let Some(text) = seen.trouble
        && seen.quiet >= TROUBLE_QUIET
    {
        return Verdict::HouseDown(format!("provider said \"{text}\""));
    }
    if let (Some(used), Some(budget)) = (seen.tokens, limits.budget) {
        if used >= budget {
            return Verdict::Kia(format!("out of health: {used} of {budget} tokens"));
        }
        if used >= budget / 2 && !seen.compacted && seen.quiet >= PAUSE {
            return Verdict::Compact;
        }
    }
    if seen.quiet >= limits.stall {
        return Verdict::Kia(format!("stalled: nothing for {}s", seen.quiet.as_secs()));
    }
    Verdict::Keep
}

#[derive(Debug, Clone)]
pub struct Slot {
    pub name: String,
    pub slots: u32,
    pub busy: u32,
    /// Rested until then.
    pub down_until: Option<Instant>,
    /// Passed its probe; houses without a probe are always ready.
    pub ready: bool,
}

/// Provider capacity. A unit takes a slot or waits.
#[derive(Debug, Clone, Default)]
pub struct Houses(pub Vec<Slot>);

impl Houses {
    pub fn get(&mut self, name: &str) -> Option<&mut Slot> {
        self.0.iter_mut().find(|h| h.name == name)
    }

    pub fn is_down(slot: &Slot, now: Instant) -> bool {
        slot.down_until.is_some_and(|t| now < t)
    }

    /// Take a slot in the first house of the ladder that can have one.
    pub fn take(&mut self, ladder: &[String], now: Instant) -> Option<String> {
        for name in ladder {
            if let Some(h) = self.get(name)
                && h.ready
                && !Houses::is_down(h, now)
                && h.busy < h.slots
            {
                h.busy += 1;
                return Some(h.name.clone());
            }
        }
        None
    }

    pub fn release(&mut self, name: &str) {
        if let Some(h) = self.get(name) {
            h.busy = h.busy.saturating_sub(1);
        }
    }

    pub fn rest(&mut self, name: &str, until: Instant) {
        if let Some(h) = self.get(name) {
            h.down_until = Some(until);
        }
    }
}
