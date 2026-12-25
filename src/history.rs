//! One timeline from H1's own records: the saved events and the version
//! store, merged oldest first. The store is the truth for versions (only
//! the last 4096 events are kept), so a version event never adds a second
//! line for a version the store already lists.

use crate::bus::Event;
use crate::versions::{Version, Who};
use std::collections::HashSet;

/// One line of the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub at_ms: i64,
    pub text: String,
}

/// The same name cleaning the version store's log filter uses.
fn clean(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        "unit".into()
    } else {
        out
    }
}

fn wanted(filter: &Who, unit: &str, attempt: Option<u32>) -> bool {
    if !filter.unit.is_empty() && clean(&filter.unit) != clean(unit) {
        return false;
    }
    match attempt {
        Some(attempt) => filter.attempt == 0 || filter.attempt == attempt,
        // Events name a unit but no attempt, so only the unit can filter them.
        None => true,
    }
}

/// Merge saved events and stored versions into one timeline, oldest first.
/// `filter` works as it does for `h1 log`: an empty unit keeps everything,
/// attempt 0 keeps every attempt. Token counts are noise and are skipped;
/// version events are skipped too, because the version itself is listed
/// from the store, once, even when its event has aged out of the ring. Those
/// marked "(in this version)" name a further action and are kept.
pub fn merge(events: &[Event], versions: &[Version], filter: &Who) -> Vec<Entry> {
    // (at_ms, rank, order, text): at one instant, events come before the
    // version they led to; versions keep the store's order reversed, so a
    // parent precedes its child within one second.
    let mut rows: Vec<(i64, u8, usize, String)> = Vec::new();
    let mut events: Vec<&Event> = events.iter().collect();
    events.sort_by_key(|e| e.seq);
    for (order, event) in events.into_iter().enumerate() {
        // An action that changed nothing has no version of its own: its
        // event is the only record, so it stays.
        let listed_below = event.kind == "version" && !event.detail.ends_with("(in this version)");
        if event.kind == "tokens" || listed_below {
            continue;
        }
        if !wanted(filter, &event.pane, None) {
            continue;
        }
        let mut text = event.kind.clone();
        if !event.pane.is_empty() {
            text.push(' ');
            text.push_str(&event.pane);
        }
        if !event.detail.is_empty() {
            text.push(' ');
            text.push_str(&event.detail);
        }
        rows.push((
            i64::try_from(event.at_ms).unwrap_or(i64::MAX),
            0,
            order,
            text,
        ));
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for (order, version) in versions.iter().rev().enumerate() {
        if !seen.insert(version.id.0.as_str()) {
            continue;
        }
        if !wanted(filter, &version.who.unit, Some(version.who.attempt)) {
            continue;
        }
        rows.push((
            version.time.saturating_mul(1000),
            1,
            order,
            format!(
                "version {} {}/{} {}",
                version.id, version.who.unit, version.who.attempt, version.why
            ),
        ));
    }
    rows.sort_by_key(|a| (a.0, a.1, a.2));
    rows.into_iter()
        .map(|(at_ms, _, _, text)| Entry { at_ms, text })
        .collect()
}
