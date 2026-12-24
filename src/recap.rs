//! A recap a planner can use, made from H1's own records: the saved
//! events say how each unit ended, the version store says what it
//! changed. No daemon and no agent-written report is needed.
//!
//! Event kinds (written in units.rs and daemon.rs): `done` is a win,
//! `failed` is giving up (or a failed dependency), `kia` is one attempt
//! lost with a replacement coming, `owner` is waiting on the owner, and
//! `unknown` is an action whose outcome the daemon could not confirm.

use crate::bus::Event;
use crate::versions::{Version, Who};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    Done,
    Failed,
    Going,
    Unknown,
}

impl Ending {
    fn label(self) -> &'static str {
        match self {
            Ending::Done => "done",
            Ending::Failed => "failed",
            Ending::Going => "still going",
            Ending::Unknown => "unknown",
        }
    }
}

struct Unit {
    name: String,
    first_ms: i64,
    ending: Ending,
    reason: String,
    attempts: u32,
    files: BTreeSet<String>,
    more_files: bool,
    last_version: Option<String>,
    last_parent: Option<String>,
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One name from a `why` file list: plain, or quoted as the store
/// writes names holding a space, comma or quote.
fn file_name(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    if !token.starts_with('"') {
        let plain = !token.chars().any(|c| c.is_whitespace() || c == '"');
        return plain.then(|| token.to_owned());
    }
    let inner = token.strip_prefix('"')?.strip_suffix('"')?;
    let mut name = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            name.push(c);
            continue;
        }
        match chars.next()? {
            'n' => name.push('\n'),
            'r' => name.push('\r'),
            't' => name.push('\t'),
            '0' => name.push('\0'),
            'u' => {
                let hex: String = chars.by_ref().take_while(|c| *c != '}').collect();
                let hex = hex.strip_prefix('{')?;
                name.push(char::from_u32(u32::from_str_radix(hex, 16).ok()?)?);
            }
            other => name.push(other),
        }
    }
    Some(name)
}

/// A whole file list, split on commas outside quotes.
fn file_list(tail: &str) -> Option<Vec<String>> {
    let mut tokens: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut chars = tail.chars().peekable();
    while let Some(c) = chars.next() {
        if escaped {
            token.push(c);
            escaped = false;
        } else if quoted && c == '\\' {
            token.push(c);
            escaped = true;
        } else if c == '"' {
            token.push(c);
            quoted = !quoted;
        } else if !quoted && c == ',' && chars.peek() == Some(&' ') {
            chars.next();
            tokens.push(std::mem::take(&mut token));
        } else {
            token.push(c);
        }
    }
    if quoted {
        return None;
    }
    tokens.push(token);
    tokens.iter().map(|t| file_name(t)).collect()
}

/// Files a version changed, as recorded in its `why`: the store appends
/// `: file, file +N more` (first few names only) when a parent exists.
fn files_in_why(why: &str) -> (Vec<String>, bool) {
    let (why, more) = match why.rsplit_once(" +") {
        Some((head, tail))
            if tail
                .strip_suffix(" more")
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) =>
        {
            (head, true)
        }
        _ => (why, false),
    };
    // The action itself may hold a colon; take the first split whose
    // tail is a whole file list, quoted names and all.
    for (at, _) in why.match_indices(": ") {
        if let Some(files) = file_list(&why[at + 2..]) {
            return (files, more);
        }
    }
    (Vec::new(), more)
}

/// `gave up after N tries`, as written into the `failed` event detail.
fn tries_in(detail: &str) -> u32 {
    let words: Vec<&str> = detail.split_whitespace().collect();
    words
        .windows(2)
        .find(|pair| pair[1] == "tries")
        .and_then(|pair| pair[0].parse().ok())
        .unwrap_or(0)
}

/// What the records say about each unit, in the order first seen.
fn collect(events: &[Event], versions: &[Version], filter: &Who) -> Vec<Unit> {
    let wanted = |unit: &str| filter.unit.is_empty() || filter.unit == unit;
    let mut units: BTreeMap<String, Unit> = BTreeMap::new();
    let unit = |units: &mut BTreeMap<String, Unit>, name: &str, at_ms: i64| {
        let entry = units.entry(name.to_owned()).or_insert_with(|| Unit {
            name: name.to_owned(),
            first_ms: at_ms,
            ending: Ending::Unknown,
            reason: "no events recorded".into(),
            attempts: 0,
            files: BTreeSet::new(),
            more_files: false,
            last_version: None,
            last_parent: None,
        });
        entry.first_ms = entry.first_ms.min(at_ms);
    };
    // Only a unit's own life, or a version from one of its attempts, makes
    // it a unit: houses, services and the search index name panes too.
    for event in events {
        let lifecycle = matches!(
            event.kind.as_str(),
            "spawned" | "done" | "failed" | "kia" | "owner" | "unknown"
        );
        if lifecycle && !event.pane.is_empty() && wanted(&event.pane) {
            unit(
                &mut units,
                &event.pane,
                i64::try_from(event.at_ms).unwrap_or(i64::MAX),
            );
        }
    }
    for version in versions {
        if version.who.attempt > 0 && wanted(&version.who.unit) {
            unit(
                &mut units,
                &version.who.unit,
                version.time.saturating_mul(1000),
            );
        }
    }

    // How each unit ended: walk its events in order, so a rerun after a
    // terminal event (a later kia/owner) is still going, not done.
    let mut ordered: Vec<&Event> = events.iter().collect();
    ordered.sort_by_key(|event| event.seq);
    for event in ordered {
        let Some(unit) = units.get_mut(&event.pane) else {
            continue;
        };
        let detail = one_line(&event.detail);
        match event.kind.as_str() {
            "sent_back" => {
                unit.ending = Ending::Going;
                unit.reason = format!("sent back by review: {detail}");
            }
            "spawned" => {
                unit.ending = Ending::Going;
                unit.reason = if detail.is_empty() {
                    "running".into()
                } else {
                    format!("spawned: {detail}")
                };
            }
            "done" => {
                unit.ending = Ending::Done;
                unit.reason = if detail.is_empty() {
                    "objective met".into()
                } else {
                    detail
                };
            }
            "failed" => {
                unit.ending = Ending::Failed;
                unit.attempts = unit.attempts.max(tries_in(&detail));
                unit.reason = if detail.is_empty() {
                    "gave up".into()
                } else {
                    detail
                };
            }
            "kia" => {
                unit.ending = Ending::Going;
                unit.attempts += 1;
                unit.reason = format!("lost an attempt: {detail}; waiting to retry");
            }
            "owner" => {
                unit.ending = Ending::Going;
                unit.reason = if detail.is_empty() {
                    "waiting on the owner".into()
                } else {
                    detail
                };
            }
            "unknown" => {
                unit.ending = Ending::Unknown;
                unit.reason = if detail.is_empty() {
                    "outcome not confirmed".into()
                } else {
                    detail
                };
            }
            "tokens" | "version" | "indexed" => {}
            kind => {
                if unit.ending == Ending::Unknown {
                    unit.ending = Ending::Going;
                    unit.reason = if detail.is_empty() {
                        format!("last record: {kind}")
                    } else {
                        format!("last record: {kind} {detail}")
                    };
                }
            }
        }
    }

    // Attempts, changed files and the last version, from the store. The
    // last version is the one no other version of this unit builds on.
    for (name, unit) in units.iter_mut() {
        let mine: Vec<&Version> = versions.iter().filter(|v| &v.who.unit == name).collect();
        let parents: HashSet<&str> = mine
            .iter()
            .filter_map(|v| v.parent.as_ref().map(|p| p.0.as_str()))
            .collect();
        for version in &mine {
            unit.attempts = unit.attempts.max(version.who.attempt);
            if version.parent.is_some() {
                let (files, more) = files_in_why(&version.why);
                unit.files.extend(files);
                unit.more_files |= more;
            }
        }
        let last = mine
            .iter()
            .filter(|v| !parents.contains(v.id.0.as_str()))
            .max_by(|a, b| (a.time, &a.id.0).cmp(&(b.time, &b.id.0)));
        unit.last_version = last.map(|v| v.id.to_string());
        unit.last_parent = last.and_then(|v| v.parent.as_ref().map(|p| p.to_string()));
        unit.attempts = unit.attempts.max(1);
    }

    let mut units: Vec<Unit> = units.into_values().collect();
    units.sort_by(|a, b| (a.first_ms, &a.name).cmp(&(b.first_ms, &b.name)));
    units
}

/// Summarise events and versions as Markdown: one section per unit, then
/// a `Not finished` section listing every unit that did not end done,
/// with its reason, ready to paste into a new plan's briefs. `filter`
/// works as it does for `h1 history`: an empty unit keeps everything.
/// Deterministic: same records, same text.
pub fn recap(events: &[Event], versions: &[Version], filter: &Who) -> String {
    let units = collect(events, versions, filter);
    let mut lines: Vec<String> = vec!["# Recap".into(), String::new()];
    if units.is_empty() {
        lines.push("No units recorded.".into());
        lines.push(String::new());
    }
    for unit in &units {
        lines.push(format!("## {}", unit.name));
        lines.push(String::new());
        lines.push(format!(
            "- Ending: {} — {}",
            unit.ending.label(),
            unit.reason
        ));
        lines.push(format!("- Attempts: {}", unit.attempts));
        if unit.files.is_empty() && !unit.more_files {
            lines.push("- Files changed: none recorded".into());
        } else if unit.files.is_empty() {
            lines.push("- Files changed: (and more)".into());
        } else {
            let files: Vec<String> = unit
                .files
                .iter()
                .map(|f| {
                    let shown = f.replace('\n', "\\n").replace('\r', "\\r");
                    if shown.contains('`') {
                        format!("`` {shown} ``")
                    } else {
                        format!("`{shown}`")
                    }
                })
                .collect();
            let more = if unit.more_files { " (and more)" } else { "" };
            lines.push(format!("- Files changed: {}{more}", files.join(", ")));
        }
        match &unit.last_version {
            Some(id) => lines.push(format!("- Last version: `{id}`")),
            None => lines.push("- Last version: none".into()),
        }
        lines.push(String::new());
    }
    lines.push("## Not finished".into());
    lines.push(String::new());
    let unfinished: Vec<&Unit> = units.iter().filter(|u| u.ending != Ending::Done).collect();
    if unfinished.is_empty() {
        lines.push("Every unit finished done.".into());
    }
    for unit in unfinished {
        let version = unit.last_version.as_deref().unwrap_or("none");
        lines.push(format!(
            "- {}: {} — {} (attempts: {}; last version: `{version}`)",
            unit.name,
            unit.ending.label(),
            unit.reason,
            unit.attempts
        ));
    }
    lines.join("\n") + "\n"
}

/// A job file name stem: only letters, digits, `-` and `_` survive.
fn job_file_stem(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if stem.is_empty() { "unit".into() } else { stem }
}

/// The text of one job file: everything the next agent needs to pick
/// up a unit that did not finish, in plain words it can act on.
fn job_text(unit: &Unit) -> String {
    let mut lines = vec![
        format!("# {} — finish this unit", unit.name),
        String::new(),
        format!(
            "Unit `{}` did not finish. Pick it up from where it stopped and finish its original objective. Do not start over unless the records below show the earlier work is unusable.",
            unit.name
        ),
        String::new(),
        format!("- How it ended: {} — {}", unit.ending.label(), unit.reason),
        format!("- Attempts so far: {}", unit.attempts),
    ];
    if unit.files.is_empty() && !unit.more_files {
        lines.push("- Files it changed: none recorded".into());
    } else if unit.files.is_empty() {
        lines.push("- Files it changed: names not recorded (and more)".into());
    } else {
        let files: Vec<String> = unit
            .files
            .iter()
            .map(|f| format!("`{}`", f.replace('\n', "\\n").replace('\r', "\\r")))
            .collect();
        let more = if unit.more_files {
            " (and more; this list may be incomplete)"
        } else {
            ""
        };
        lines.push(format!("- Files it changed: {}{more}", files.join(", ")));
    }
    match &unit.last_version {
        Some(id) => {
            lines.push(format!("- Last version: `{id}`"));
            if let Some(parent) = &unit.last_parent {
                lines.push(format!(
                    "- See what that version changed: `h1 diff {parent} {id}`"
                ));
            }
            lines.push(format!(
                "- Look at that state in a fresh folder: `h1 fork {id} <new-folder>`"
            ));
        }
        None => lines.push(
            "- Last version: none recorded, so there is nothing to diff or fork; work from the files as they are."
                .into(),
        ),
    }
    lines.push(String::new());
    lines.push(
        "Check the files above before changing them, fix the cause named in how it ended, and verify the objective is met before reporting done."
            .into(),
    );
    lines.join("\n") + "\n"
}

/// What `write_jobs` did, path by path.
pub struct JobFiles {
    pub written: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
}

/// Write `DIR/<unit>.md` for every unit that did not end done, ready
/// for a production with `jobs = \"DIR\"`. Creates DIR if missing and
/// never overwrites a file that exists; existing paths are skipped.
pub fn write_jobs(
    dir: &Path,
    events: &[Event],
    versions: &[Version],
    filter: &Who,
) -> Result<JobFiles, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut out = JobFiles {
        written: Vec::new(),
        skipped: Vec::new(),
    };
    for unit in collect(events, versions, filter)
        .iter()
        .filter(|u| u.ending != Ending::Done)
    {
        let path = dir.join(format!("{}.md", job_file_stem(&unit.name)));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(job_text(unit).as_bytes())
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                out.written.push(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                out.skipped.push(path);
            }
            Err(e) => return Err(format!("cannot write {}: {e}", path.display())),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_panes_are_not_units() {
        let at = |seq, kind: &str, pane: &str| Event {
            seq,
            at_ms: seq * 1000,
            kind: kind.into(),
            pane: pane.into(),
            detail: String::new(),
        };
        let events = [
            at(1, "spawned", "u"),
            at(2, "done", "u"),
            at(3, "indexed", "u.1@abc"),
            at(4, "house", "muse"),
        ];
        let text = recap(&events, &[], &Who::new("", 0));
        assert!(text.contains("## u\n"), "{text}");
        assert!(!text.contains("muse") && !text.contains("u.1"), "{text}");
        assert!(text.contains("Every unit finished done."), "{text}");
    }
    use crate::versions::VersionId;

    fn event(seq: u64, kind: &str, pane: &str, detail: &str) -> Event {
        Event {
            seq,
            at_ms: seq * 1000,
            kind: kind.into(),
            pane: pane.into(),
            detail: detail.into(),
        }
    }

    fn version(id: &str, parent: Option<&str>, unit: &str, attempt: u32, why: &str) -> Version {
        Version {
            id: VersionId(id.into()),
            parent: parent.map(|p| VersionId(p.into())),
            who: Who::new(unit, attempt),
            why: why.into(),
            time: id.len() as i64,
        }
    }

    #[test]
    fn done_unit() {
        let events = [event(1, "done", "alpha", "objective met")];
        let versions = [
            version("v1", None, "alpha", 1, "start"),
            version("v22", Some("v1"), "alpha", 1, "end: src/a.rs, README.md"),
        ];
        let text = recap(&events, &versions, &Who::new("", 0));
        assert!(text.contains("## alpha"), "{text}");
        assert!(text.contains("- Ending: done — objective met"), "{text}");
        assert!(text.contains("- Attempts: 1"), "{text}");
        assert!(
            text.contains("- Files changed: `README.md`, `src/a.rs`"),
            "{text}"
        );
        assert!(text.contains("- Last version: `v22`"), "{text}");
        assert!(text.contains("Every unit finished done."), "{text}");
    }

    #[test]
    fn a_rerun_after_done_is_still_going() {
        let events = [
            event(1, "spawned", "alpha", "pi"),
            event(2, "done", "alpha", "objective met"),
            event(3, "spawned", "alpha", "pi"),
        ];
        let text = recap(&events, &[], &Who::new("", 0));
        assert!(text.contains("- Ending: still going"), "{text}");
        assert!(!text.contains("Every unit finished done."), "{text}");
    }

    #[test]
    fn failed_unit_is_not_finished() {
        let events = [
            event(1, "kia", "beta", "stalled"),
            event(2, "failed", "beta", "stalled; gave up after 3 tries"),
        ];
        let text = recap(&events, &[], &Who::new("", 0));
        assert!(
            text.contains("- Ending: failed — stalled; gave up after 3 tries"),
            "{text}"
        );
        assert!(text.contains("- Attempts: 3"), "{text}");
        assert!(
            text.contains("- beta: failed — stalled; gave up after 3 tries"),
            "{text}"
        );
    }

    #[test]
    fn retried_then_done() {
        let events = [
            event(1, "kia", "gamma", "house down"),
            event(2, "done", "gamma", "objective met"),
        ];
        let versions = [
            version("v1", None, "gamma", 1, "start"),
            version("v22", Some("v1"), "gamma", 2, "start"),
            version("v333", Some("v22"), "gamma", 2, "end: src/b.rs +4 more"),
        ];
        let text = recap(&events, &versions, &Who::new("", 0));
        assert!(text.contains("- Ending: done"), "{text}");
        assert!(text.contains("- Attempts: 2"), "{text}");
        assert!(
            text.contains("- Files changed: `src/b.rs` (and more)"),
            "{text}"
        );
        assert!(text.contains("- Last version: `v333`"), "{text}");
    }

    #[test]
    fn unfinished_units_are_listed_with_reasons() {
        let events = [
            event(1, "kia", "delta", "stalled"),
            event(2, "owner", "epsilon", "waiting on the owner: approve"),
        ];
        let versions = [version("v1", None, "zeta", 1, "start")];
        let text = recap(&events, &versions, &Who::new("", 0));
        assert!(
            text.contains("- delta: still going — lost an attempt: stalled"),
            "{text}"
        );
        assert!(
            text.contains("- epsilon: still going — waiting on the owner: approve"),
            "{text}"
        );
        assert!(
            text.contains("- zeta: unknown — no events recorded"),
            "{text}"
        );
        // Same records in another order, same text.
        let shuffled = [events[1].clone(), events[0].clone()];
        assert_eq!(text, recap(&shuffled, &versions, &Who::new("", 0)));
        // A unit filter keeps only that unit.
        let only = recap(&events, &versions, &Who::new("delta", 0));
        assert!(
            only.contains("## delta") && !only.contains("epsilon"),
            "{only}"
        );
    }

    #[test]
    fn job_text_tells_the_next_agent_how_to_pick_up() {
        let events = [
            event(1, "kia", "beta", "stalled"),
            event(2, "failed", "beta", "stalled; gave up after 3 tries"),
        ];
        let versions = [
            version("v1", None, "beta", 1, "start"),
            version("v22", Some("v1"), "beta", 3, "end: src/a.rs"),
        ];
        let units = collect(&events, &versions, &Who::new("", 0));
        assert_eq!(units.len(), 1);
        let text = job_text(&units[0]);
        assert!(text.contains("# beta — finish this unit"), "{text}");
        assert!(
            text.contains("- How it ended: failed — stalled; gave up after 3 tries"),
            "{text}"
        );
        assert!(text.contains("- Attempts so far: 3"), "{text}");
        assert!(text.contains("- Files it changed: `src/a.rs`"), "{text}");
        assert!(text.contains("- Last version: `v22`"), "{text}");
        assert!(text.contains("`h1 diff v1 v22`"), "{text}");
        assert!(text.contains("`h1 fork v22 <new-folder>`"), "{text}");
        assert_eq!(job_file_stem("a/b c.d_e-f"), "a-b-c-d_e-f");
        assert_eq!(job_file_stem(""), "unit");
    }
}
