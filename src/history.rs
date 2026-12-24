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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::versions::VersionId;

    fn event(seq: u64, at_ms: u64, kind: &str, pane: &str, detail: &str) -> Event {
        Event {
            seq,
            at_ms,
            kind: kind.into(),
            pane: pane.into(),
            detail: detail.into(),
        }
    }

    fn version(id: &str, unit: &str, attempt: u32, why: &str, time: i64) -> Version {
        Version {
            id: VersionId(id.into()),
            parent: None,
            who: Who::new(unit, attempt),
            why: why.into(),
            time,
        }
    }

    fn texts(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.text.as_str()).collect()
    }

    #[test]
    fn a_version_appears_once_even_with_its_event() {
        let events = [
            event(1, 1_000, "spawned", "u", "pi"),
            event(2, 2_500, "version", "u", "abcdef012345 tool edit: a.txt"),
            event(3, 2_600, "tokens", "u", "1234"),
        ];
        // Newest first, as the store lists them; the older version has no
        // event left and still appears.
        let versions = [
            version("abcdef0123456789", "u", 1, "tool edit: a.txt", 2),
            version("0000111122223333", "u", 1, "start", 1),
        ];
        let entries = merge(&events, &versions, &Who::new("", 0));
        assert_eq!(
            texts(&entries),
            [
                "spawned u pi",
                "version 000011112222 u/1 start",
                "version abcdef012345 u/1 tool edit: a.txt",
            ]
        );
    }

    #[test]
    fn an_action_without_its_own_version_is_kept() {
        let detail = "abcdef012345 tool read (in this version)";
        let events = [event(1, 2_000, "version", "u", detail)];
        let versions = [version("abcdef0123456789", "u", 1, "tool edit: a.txt", 1)];
        let entries = merge(&events, &versions, &Who::new("", 0));
        assert_eq!(
            texts(&entries),
            [
                "version abcdef012345 u/1 tool edit: a.txt",
                "version u abcdef012345 tool read (in this version)",
            ]
        );
    }

    #[test]
    fn oldest_first_across_both_sources() {
        let events = [event(7, 5_000, "exited", "u", "done")];
        let versions = [version("abcdef0123456789", "u", 1, "start", 1)];
        let entries = merge(&events, &versions, &Who::new("", 0));
        assert_eq!(entries[0].at_ms, 1_000);
        assert_eq!(entries[1].at_ms, 5_000);
    }

    #[test]
    fn a_unit_filter_keeps_only_that_unit() {
        let events = [
            event(1, 1_000, "spawned", "u", "pi"),
            event(2, 1_100, "spawned", "v", "pi"),
            event(3, 1_200, "plan", "", "up plan.bp"),
        ];
        let versions = [
            version("bbbbbbbbbbbb1111", "u", 2, "later try", 3),
            version("aaaaaaaaaaaa1111", "u", 1, "first try", 2),
            version("cccccccccccc1111", "v", 1, "other unit", 2),
        ];
        let entries = merge(&events, &versions, &Who::new("u", 0));
        assert_eq!(
            texts(&entries),
            [
                "spawned u pi",
                "version aaaaaaaaaaaa u/1 first try",
                "version bbbbbbbbbbbb u/2 later try",
            ]
        );
        // An attempt narrows versions; events carry no attempt to narrow by.
        let entries = merge(&events, &versions, &Who::new("u", 2));
        assert_eq!(
            texts(&entries),
            ["spawned u pi", "version bbbbbbbbbbbb u/2 later try"]
        );
    }
}
