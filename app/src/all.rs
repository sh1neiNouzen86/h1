//! One view of every live run on this machine, in the look of `src/canvas.html`.
//!
//! Runs are found as `h1 canvas --all` finds them: from the daemon records
//! under H1's state folder. Looking never starts a daemon.

use crate::daemon::{Daemon, Pane, output, panes};
use crate::{MONO, line, plain, x_y};
use gpui::{
    AnyElement, App, BorderStyle, Bounds, ClipboardItem, ContentMask, Context, Div, FocusHandle,
    FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, PinchEvent, Pixels, Point, ScrollEvent, ScrollHandle, SharedString, Stateful,
    Window, canvas, div, fill, font, point, prelude::*, px, quad, relative, rgb, size,
};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const PAD: f32 = 6.0;
const HEAD: f32 = 26.0;
const GAP: f32 = 28.0;
const ROW: f32 = 13.0;
const TEXT_SIZE: f32 = 11.0;
const NODE: (f32, f32) = (220.0, 92.0);
const COLUMN: f32 = 250.0;
const LEVEL: f32 = 150.0;
const INSET: f32 = 16.0;
const TITLE: f32 = 62.0;
const CHAT: f32 = 380.0;
const LIST: f32 = 232.0;

/// The page's colours; the desktop's theme replaces the first five.
#[derive(Clone, Copy)]
struct Look {
    background: u32,
    foreground: u32,
    accent: u32,
    muted: u32,
    selection: u32,
}

impl Default for Look {
    fn default() -> Look {
        Look {
            background: 0x0d0807,
            foreground: 0xf3e6df,
            accent: 0xe8402e,
            muted: 0x9c7a70,
            selection: 0x3d1a14,
        }
    }
}

fn mix(a: u32, b: u32, part: f32) -> u32 {
    let channel = |shift: u32| {
        let (x, y) = (((a >> shift) & 255) as f32, ((b >> shift) & 255) as f32);
        ((x + (y - x) * part).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

impl Look {
    fn from(theme: &Value) -> Look {
        let mut look = Look::default();
        let take = |name: &str, into: &mut u32| {
            if let Some(c) = theme[name].as_str().and_then(|s| s.strip_prefix('#')) {
                // Only #rgb and #rrggbb; an alpha channel or a stray
                // digit would silently become the wrong colour.
                let parsed = match c.len() {
                    3 => u32::from_str_radix(c, 16).ok().map(|v| {
                        let (r, g, b) = ((v >> 8) & 15, (v >> 4) & 15, v & 15);
                        ((r * 17) << 16) | ((g * 17) << 8) | (b * 17)
                    }),
                    6 => u32::from_str_radix(c, 16).ok(),
                    _ => None,
                };
                if let Some(c) = parsed {
                    *into = c;
                }
            }
        };
        take("background", &mut look.background);
        take("foreground", &mut look.foreground);
        take("accent", &mut look.accent);
        take("muted", &mut look.muted);
        take("selection", &mut look.selection);
        look
    }

    fn side(&self) -> u32 {
        mix(self.background, self.foreground, 0.05)
    }
    fn card(&self) -> u32 {
        mix(self.background, self.foreground, 0.08)
    }
    fn line(&self) -> u32 {
        mix(self.background, self.foreground, 0.14)
    }
}

/// Display cells a character takes: wide scripts and emoji take two,
/// combining marks and joiners take none, the rest one. Enough for the
/// label fits below; terminal screens arrive already cell-padded.
fn cell(c: char) -> usize {
    match c as u32 {
        0x300..=0x36f
        | 0x483..=0x489
        | 0x591..=0x5bd
        | 0x610..=0x61a
        | 0x64b..=0x65f
        | 0x20d0..=0x20f0
        | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f
        | 0x200d => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe10..=0xfe19
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x2fffd
        | 0x30000..=0x3fffd => 2,
        _ => 1,
    }
}

fn cells(text: &str) -> usize {
    text.chars().map(cell).sum()
}

/// Cut to `most` display cells, marking the cut so a clipped name does
/// not read as the whole name.
fn short(text: &str, most: usize) -> String {
    if cells(text) <= most {
        return text.to_owned();
    }
    if most == 0 {
        return String::new();
    }
    let mut cut = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + cell(c) > most - 1 {
            break;
        }
        used += cell(c);
        cut.push(c);
    }
    cut.push('…');
    cut
}

/// Cut to `most` display cells with no mark: a wide character that
/// would straddle the edge is left out whole.
fn clip(text: &str, most: usize) -> String {
    let mut cut = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + cell(c) > most {
            break;
        }
        used += cell(c);
        cut.push(c);
    }
    cut
}

/// Bytes a key press sends to a terminal: named and function keys as
/// their xterm sequences with the modifier parameter, Alt as an ESC
/// prefix, Ctrl+letter as its control code, anything else as typed.
fn key_bytes(
    key: &str,
    control: bool,
    alt: bool,
    shift: bool,
    text: Option<&str>,
) -> Option<String> {
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * control as u8;
    let csi = |last: char| {
        if m == 1 {
            format!("\x1b[{last}")
        } else {
            format!("\x1b[1;{m}{last}")
        }
    };
    let tilde = |n: u8| {
        if m == 1 {
            format!("\x1b[{n}~")
        } else {
            format!("\x1b[{n};{m}~")
        }
    };
    let plain = |s: &str| {
        if alt {
            format!("\x1b{s}")
        } else {
            s.to_owned()
        }
    };
    match key {
        "enter" => Some(plain("\r")),
        "tab" if shift => Some("\x1b[Z".to_owned()),
        "tab" => Some(plain("\t")),
        "escape" => Some("\x1b".to_owned()),
        "backspace" => Some(plain("\x7f")),
        "up" => Some(csi('A')),
        "down" => Some(csi('B')),
        "right" => Some(csi('C')),
        "left" => Some(csi('D')),
        "home" => Some(csi('H')),
        "end" => Some(csi('F')),
        "insert" => Some(tilde(2)),
        "delete" => Some(tilde(3)),
        "pageup" => Some(tilde(5)),
        "pagedown" => Some(tilde(6)),
        "f1" | "f2" | "f3" | "f4" => {
            let last = ['P', 'Q', 'R', 'S'][key[1..].parse::<usize>().unwrap() - 1];
            Some(if m == 1 {
                format!("\x1bO{last}")
            } else {
                csi(last)
            })
        }
        "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12" => {
            let n = [15, 17, 18, 19, 20, 21, 23, 24][key[1..].parse::<usize>().unwrap() - 5];
            Some(tilde(n))
        }
        "space" if control => Some(plain("\0")),
        _ if control => key
            .chars()
            .next()
            .filter(|_| key.len() == 1)
            .and_then(|c| match c {
                '?' => Some('\x7f'),
                '@'..='_' | 'a'..='z' => Some((c.to_ascii_uppercase() as u8 & 31) as char),
                _ => None,
            })
            .map(|c| plain(&c.to_string())),
        _ => text.map(plain),
    }
}

fn state_colour(state: &str) -> u32 {
    match state {
        "running" | "healthy" => 0x2f9e5b,
        "starting" | "unhealthy" => 0xc99a2e,
        "done" => 0x3b82c4,
        "kia" | "failed" => 0xd64545,
        _ => 0x2b323d,
    }
}

/// Where H1 keeps its state, by the same rules as `scope::home`.
fn home() -> Option<PathBuf> {
    let var = |n: &str| {
        std::env::var_os(n)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("H1_HOME")
        .or_else(|| var("XDG_STATE_HOME").map(|p| p.join("h1")))
        .or_else(|| var("HOME").map(|p| p.join(".local/state/h1")))
}

/// The daemons on record: scope, address, token.
fn records() -> Vec<(String, String, String)> {
    let Some(entries) = home().and_then(|h| std::fs::read_dir(h.join("scopes")).ok()) else {
        return Vec::new();
    };
    // Sorted, and one record per scope: read_dir order is arbitrary, and
    // a stale duplicate would shadow the live daemon for sends.
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter_map(|dir| {
            let text = std::fs::read_to_string(dir.join("daemon.json")).ok()?;
            let v: Value = serde_json::from_str(&text).ok()?;
            let port = u16::try_from(v["port"].as_u64()?)
                .ok()
                .filter(|p| *p != 0)?;
            Some((
                v["scope"].as_str()?.to_owned(),
                format!("127.0.0.1:{port}"),
                v["token"].as_str()?.to_owned(),
            ))
        })
        .filter(|(scope, _, _)| seen.insert(scope.clone()))
        .collect()
}

#[derive(Clone)]
struct Live {
    scope: String,
    panes: Vec<Pane>,
    /// The daemon's account of its plan, or null.
    run: Value,
    events: Vec<Value>,
    feed: Vec<Value>,
    theme: Value,
}

impl Live {
    fn read(record: (String, String, String), old: Option<&Live>, feed: bool) -> Option<Live> {
        let (scope, host, token) = record;
        let daemon = Daemon::at(scope.clone().into(), host, token);
        let held: &[Pane] = old.map_or(&[], |o| &o.panes);
        let known: HashMap<String, u64> = held.iter().map(|p| (p.id.to_string(), p.rev)).collect();
        let v = daemon
            .ask(
                "state",
                &json!({ "known": known, "screens": true, "since": 0 }),
            )
            .ok()?;
        let feed = if feed || old.is_none() {
            daemon
                .ask("feed", &json!({}))
                .ok()
                .and_then(|f| f["entries"].as_array().cloned())
                .unwrap_or_default()
        } else {
            old.map_or_else(Vec::new, |o| o.feed.clone())
        };
        Some(Live {
            scope,
            panes: panes(&v, held),
            run: v["run"].clone(),
            events: v["events"].as_array().cloned().unwrap_or_default(),
            feed,
            theme: v["theme"].clone(),
        })
    }

    /// Ask every daemon at once: a hung one must not stall the rest.
    fn all(old: &[Live], feed: bool) -> Vec<Live> {
        let mut found: Vec<Live> = std::thread::scope(|s| {
            let asked: Vec<_> = records()
                .into_iter()
                .map(|r| {
                    let before = old.iter().find(|o| o.scope == r.0);
                    s.spawn(move || Live::read(r, before, feed))
                })
                .collect();
            asked
                .into_iter()
                .filter_map(|h| h.join().ok().flatten())
                .collect()
        });
        found.sort_by(|a, b| a.scope.cmp(&b.scope));
        found.dedup_by(|a, b| a.scope == b.scope);
        found
    }

    fn list(&self, name: &str) -> &[Value] {
        self.run[name].as_array().map_or(&[], |a| a)
    }

    fn name(&self) -> String {
        let folder = self.scope.rsplit('/').next().unwrap_or(&self.scope);
        match self.run["file"].as_str().and_then(|f| f.rsplit('/').next()) {
            Some(file) => format!("{folder} · {file}"),
            None => folder.to_owned(),
        }
    }

    /// What a terminal's box says: the plan's view of it first.
    fn status(&self, p: &Pane) -> (&str, String) {
        let unit = self
            .list("units")
            .iter()
            .find(|u| u["pane"].as_u64() == Some(p.id));
        let service = self
            .list("services")
            .iter()
            .find(|s| s["pane"].as_u64() == Some(p.id));
        let mut class = if p.note.starts_with("KIA") {
            "kia"
        } else if p.note.starts_with("done") {
            "done"
        } else if let Some(state) = service.and_then(|s| s["state"].as_str()) {
            state
        } else {
            match p.exit {
                None => "running",
                Some(0) => "exited",
                Some(_) => "failed",
            }
        };
        let doing = unit.and_then(|u| u["doing"].as_str()).unwrap_or_default();
        let running = p.exit.is_none() && class == "running";
        if running && (doing.starts_with("trouble") || doing.contains("reply failed")) {
            class = "failed";
        }
        let label = if running && !doing.is_empty() {
            let tokens = unit
                .and_then(|u| u["tokens"].as_u64())
                .map_or(String::new(), |t| format!(" · {}k", (t + 500) / 1000));
            format!("{}{tokens}", doing.chars().take(40).collect::<String>())
        } else if running {
            format!("running · quiet {}s", p.quiet)
        } else {
            class.to_owned()
        };
        (class, label)
    }
}

/// `(run, terminal)`, by scope and name, so it survives a poll.
type Unit = (String, String);

#[derive(Clone)]
struct Node {
    at: (f32, f32),
    title: String,
    small: String,
    chips: Vec<(String, String)>,
    edge: Option<u32>,
}

#[derive(Clone)]
struct Tile {
    at: (f32, f32),
    size: (f32, f32),
    pane: Pane,
    class: String,
    label: String,
    house: String,
    cols: usize,
    rows: usize,
}

/// A straight piece of a plan's line: from, to, dashed.
type Link = ((f32, f32), (f32, f32), bool);

/// One run's box, everything inside placed from its corner. Held in an
/// `Rc` so a press and each repaint share it instead of copying every
/// node and tile.
struct Front {
    scope: String,
    size: (f32, f32),
    title: String,
    tag: String,
    counts: String,
    nodes: Vec<Node>,
    links: Vec<Link>,
    tiles: Vec<Tile>,
}

fn tally(live: &Live) -> String {
    let n = |state: &str| {
        live.list("units")
            .iter()
            .filter(|u| u["state"] == state)
            .count()
    };
    let alive = live.panes.iter().filter(|p| p.exit.is_none()).count();
    let mut parts = Vec::new();
    for state in ["running", "waiting", "queued", "done", "failed"] {
        if n(state) > 0 {
            parts.push(format!("{} {state}", n(state)));
        }
    }
    parts.push(format!(
        "{alive} live terminal{}",
        if alive == 1 { "" } else { "s" }
    ));
    if let Some(kia) = live.run["kia"].as_u64().filter(|k| *k > 0) {
        parts.push(format!("{kia} KIA"));
    }
    parts.join(" · ")
}

/// Shelves no wider than `wide`: where each box goes and what they cover.
fn shelve(sizes: &[(f32, f32)], wide: f32) -> (Vec<(f32, f32)>, (f32, f32)) {
    let (mut x, mut y, mut high, mut width) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut put = Vec::new();
    for &(w, h) in sizes {
        if x > 0.0 && x + w > wide {
            x = 0.0;
            y += high + GAP;
            high = 0.0;
        }
        put.push((x, y));
        x += w + GAP;
        width = width.max(x - GAP);
        high = high.max(h);
    }
    (put, (width, y + high))
}

/// The packing that shows the boxes largest in a view of this shape.
fn pack(sizes: &[(f32, f32)], view: (f32, f32)) -> (Vec<(f32, f32)>, (f32, f32)) {
    let (mut best, mut score, mut sum) = (shelve(sizes, f32::MAX), 0.0, 0.0);
    for (w, _) in sizes {
        sum += w + GAP;
        let (put, (width, height)) = shelve(sizes, sum);
        let z = (view.0 / width.max(1.0)).min(view.1 / height.max(1.0));
        if z > score {
            (best, score) = ((put, (width, height)), z);
        }
    }
    best
}

/// Where the unmoved runs' packed block can go without covering a moved run.
fn free_origin(held: (f32, f32), moved: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    if moved.is_empty() {
        return (0.0, 0.0);
    }
    let right = moved
        .iter()
        .map(|&(x, _, w, _)| x + w)
        .fold(f32::MIN, f32::max)
        + GAP;
    let below = moved
        .iter()
        .map(|&(_, y, _, h)| y + h)
        .fold(f32::MIN, f32::max)
        + GAP;
    let mut origins = vec![(0.0, 0.0), (right, 0.0), (0.0, below)];
    for &(x, y, w, h) in moved {
        origins.push((x + w + GAP, 0.0));
        origins.push((0.0, y + h + GAP));
        origins.push((x + w + GAP, y + h + GAP));
    }
    origins.sort_by(|a, b| {
        (a.0 + a.1)
            .total_cmp(&(b.0 + b.1))
            .then_with(|| a.0.total_cmp(&b.0))
    });
    origins
        .into_iter()
        .find(|&(x, y)| {
            moved.iter().all(|&(mx, my, mw, mh)| {
                x + held.0 <= mx || mx + mw <= x || y + held.1 <= my || my + mh <= y
            })
        })
        .unwrap_or((0.0, below))
}

fn front(live: &Live, terminals: bool, cell: f32) -> Front {
    let agents: Vec<&Value> = live
        .list("productions")
        .iter()
        .filter(|p| p["kind"] == "agent")
        .collect();
    // By index, not name: duplicate or empty names still get their own
    // place instead of colliding in a name map. Productions come in build
    // order, so what one waits for is already placed; an after naming a
    // duplicate resolves to its first bearer, and self-after is ignored.
    let mut depth: Vec<usize> = Vec::new();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for (i, p) in agents.iter().enumerate() {
        let d = p["after"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|a| agents[..i].iter().position(|q| q["name"] == a))
            .map(|j| depth[j] + 1)
            .max()
            .unwrap_or(0);
        depth.push(d);
        rows.resize_with(rows.len().max(d + 1), Vec::new);
        rows[d].push(i);
    }
    let wide = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut at = vec![(0.0, 0.0); agents.len()];
    for (d, row) in rows.iter().enumerate() {
        for (i, &agent) in row.iter().enumerate() {
            let x = INSET + (i as f32 + (wide - row.len()) as f32 / 2.0) * COLUMN;
            at[agent] = (x, TITLE + d as f32 * LEVEL);
        }
    }
    let (mut nodes, mut links) = (Vec::new(), Vec::new());
    for (i, p) in agents.iter().enumerate() {
        let name = p["name"].as_str().unwrap_or_default();
        let to = at[i];
        for after in p["after"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let from = agents
                .iter()
                .position(|q| q["name"] == after)
                .filter(|&j| j != i)
                .map(|j| at[j]);
            if let Some(from) = from {
                let (a, b) = (
                    (from.0 + NODE.0 / 2.0, from.1 + NODE.1),
                    (to.0 + NODE.0 / 2.0, to.1),
                );
                let mid = b.1 - (LEVEL - NODE.1) / 2.0;
                links.push((a, (a.0, mid), false));
                links.push(((a.0, mid), (b.0, mid), false));
                links.push(((b.0, mid), b, false));
            }
        }
        if p["decide"] == true {
            let (x, y) = (to.0 + NODE.0, to.1 + 25.0);
            links.push(((x, y), (x + 22.0, y), true));
            links.push(((x + 22.0, y), (x + 22.0, y + 45.0), true));
            links.push(((x + 22.0, y + 45.0), (x, y + 45.0), true));
        }
        let units: Vec<&Value> = live
            .list("units")
            .iter()
            .filter(|u| !name.is_empty() && u["production"] == name)
            .collect();
        let n = |state: &str| units.iter().filter(|u| u["state"] == state).count();
        let small: Vec<String> = ["running", "done", "failed", "waiting", "queued"]
            .iter()
            .filter(|s| n(s) > 0)
            .map(|s| format!("{} {s}", n(s)))
            .collect();
        nodes.push(Node {
            at: to,
            title: name.to_owned(),
            small: if units.is_empty() {
                "not started".to_owned()
            } else {
                small.join(" · ")
            },
            chips: units
                .iter()
                .take(4)
                .map(|u| {
                    (
                        u["name"].as_str().unwrap_or_default().to_owned(),
                        u["state"].as_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect(),
            edge: ["failed", "running", "done"]
                .iter()
                .find(|s| n(s) > 0)
                .map(|s| state_colour(s)),
        });
    }
    let graph = (
        wide as f32 * COLUMN,
        if rows.is_empty() {
            0.0
        } else {
            rows.len() as f32 * LEVEL - (LEVEL - NODE.1)
        },
    );

    // With a plan the finished terminals stay as chips; without one they are
    // all there is to look at.
    let shown: Vec<&Pane> = live
        .panes
        .iter()
        .filter(|p| terminals && (nodes.is_empty() || p.exit.is_none()))
        .collect();
    let mut tiles: Vec<Tile> = shown
        .iter()
        .map(|p| {
            let (class, label) = live.status(p);
            let cols = p.used.0.max(34).min(p.cols).max(1);
            let rows = p.used.1.max(4).min(p.rows).max(1);
            Tile {
                at: (0.0, 0.0),
                size: (
                    2.0 * PAD + cols as f32 * cell,
                    HEAD + rows as f32 * ROW + PAD,
                ),
                pane: (*p).clone(),
                class: class.to_owned(),
                label,
                house: p.command.rsplit('/').next().unwrap_or_default().to_owned(),
                cols,
                rows,
            }
        })
        .collect();
    let sizes: Vec<_> = tiles.iter().map(|t| t.size).collect();
    let (put, held) = pack(&sizes, (16.0, 9.0));
    let top = TITLE + if graph.1 > 0.0 { graph.1 + GAP } else { 0.0 };
    for (tile, (x, y)) in tiles.iter_mut().zip(put) {
        tile.at = (INSET + x, top + y);
    }
    let body = if tiles.is_empty() {
        TITLE + graph.1
    } else {
        top + held.1
    };
    let title = live.name();
    let counts = tally(live);
    let least = (cells(&title) as f32 * 11.0)
        .max(cells(&counts) as f32 * 6.5)
        .max(260.0);
    Front {
        scope: live.scope.clone(),
        size: (graph.0.max(held.0).max(least) + 2.0 * INSET, body + INSET),
        title,
        tag: match live.run["milestone"]["round"].as_u64() {
            Some(round) => format!("Run · round {round}"),
            None if live.run.is_null() => "Terminals".to_owned(),
            None => "Run".to_owned(),
        },
        counts,
        nodes,
        links,
        tiles,
    }
}

#[derive(Clone, PartialEq)]
enum Hit {
    Nothing,
    Front(usize),
    Node(usize, usize),
    Tile(usize, usize),
}

#[derive(Clone, PartialEq)]
enum Keys {
    /// Keys move the view.
    View,
    /// Keys go straight into a terminal.
    Terminal(Unit),
    /// Keys write a message.
    Say,
    /// Keys write the feed filter.
    Filter,
}

/// The web canvas rule: an empty filter keeps everything, otherwise the
/// filter must appear in "who words", ignoring case.
fn feed_matches(filter: &str, who: &str, words: &str) -> bool {
    filter.is_empty()
        || format!("{who} {words}")
            .to_lowercase()
            .contains(&filter.to_lowercase())
}

/// The web canvas rule: deep focus keeps every entry, otherwise the
/// feed keeps only the last 40.
fn feed_keep(total: usize, deep: bool) -> usize {
    if deep { total } else { total.min(40) }
}

/// The web canvas rule: follow new entries only from near the bottom, so
/// reading back through the feed is not interrupted.
fn feed_sticks(offset: Pixels, max_offset: Pixels) -> bool {
    offset + max_offset <= px(40.0)
}

/// Whether the feed keeps to its newest entry after the reader scrolls by
/// `by` (positive is toward older entries). Only the reader's own scrolling
/// changes this: entries arriving or the panel resizing do not.
fn feed_follows(was: bool, by: Pixels, offset: Pixels, max_offset: Pixels) -> bool {
    if by > px(0.0) {
        false
    } else if by < px(0.0) {
        was || feed_sticks(offset + by, max_offset)
    } else {
        was
    }
}

/// One version as `h1 log NAME` prints it, newest first:
/// `id  YYYY-MM-DD HH:MM:SSZ  unit/attempt  what` (two spaces between
/// fields; the time itself holds one space, and `what` may hold more).
#[derive(Clone, Debug, PartialEq, Eq)]
struct VersionRow {
    id: String,
    when: String,
    who: String,
    what: String,
}

/// Parse `h1 log` output into rows, keeping its newest-first order.
/// `no versions yet`, blank lines and malformed lines yield no row.
fn parse_versions(text: &str) -> Vec<VersionRow> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.trim_end().splitn(4, "  ");
            let id = parts.next()?.trim();
            let when = parts.next()?.trim();
            let who = parts.next()?.trim();
            let what = parts.next()?.trim();
            let (unit, attempt) = who.rsplit_once('/')?;
            if id.is_empty()
                || id.contains(char::is_whitespace)
                || when.is_empty()
                || unit.is_empty()
                || attempt.parse::<u32>().is_err()
            {
                return None;
            }
            Some(VersionRow {
                id: id.to_owned(),
                when: when.to_owned(),
                who: who.to_owned(),
                what: what.to_owned(),
            })
        })
        .collect()
}

/// The version before `id` in newest-first rows: the next row down.
fn version_before<'a>(rows: &'a [VersionRow], id: &str) -> Option<&'a str> {
    rows.iter()
        .position(|row| row.id == id)
        .and_then(|at| rows.get(at + 1))
        .map(|row| row.id.as_str())
}

/// The line a person copies to bring a version back; the app never runs it.
fn restore_line(id: &str) -> String {
    format!("h1 restore {id}")
}

/// The versions of the picked unit, as last read.
struct Shown {
    unit: Unit,
    rows: Vec<VersionRow>,
    error: Option<String>,
    /// The version whose changes are shown.
    open: Option<String>,
    /// The recap is shown where a version's diff would be.
    recap: bool,
    diff: String,
    asked: Option<Instant>,
    closed: bool,
}

impl Shown {
    fn new(unit: Unit) -> Shown {
        Shown {
            unit,
            rows: Vec::new(),
            error: None,
            open: None,
            recap: false,
            diff: String::new(),
            asked: None,
            closed: false,
        }
    }
}

/// What one read of the version store gave.
struct Loaded {
    rows: Vec<VersionRow>,
    diff: String,
}

const VERSIONS_EVERY: Duration = Duration::from_secs(3);
/// The most lines of a diff or recap shown; h1 has the rest.
const DIFF_LINES: usize = 200;

fn capped(all: &str, more: &str) -> String {
    let mut shown: Vec<&str> = all.lines().take(DIFF_LINES).collect();
    if all.lines().count() > DIFF_LINES {
        shown.push(more);
    }
    shown.join("\n")
}

/// Ask h1 for a unit's versions and, for an opened one, what it changed.
/// Only reads: it needs no daemon.
fn load_versions(
    h1: &str,
    scope: &str,
    name: &str,
    open: Option<&str>,
    recap: bool,
) -> Result<Loaded, String> {
    let ask = |args: &[&str]| {
        let (out, err) = output(h1, Path::new(scope), args, Duration::from_secs(10))?;
        let out = String::from_utf8_lossy(&out).into_owned();
        if out.is_empty() && !err.is_empty() {
            return Err(String::from_utf8_lossy(&err).trim().to_owned());
        }
        Ok(out)
    };
    let rows = parse_versions(&ask(&["log", name])?);
    let diff = if recap {
        capped(&ask(&["recap", name])?, "… more: h1 recap")
    } else {
        match open {
            None => String::new(),
            Some(id) => match version_before(&rows, id) {
                None => "the first version: there is nothing before it".to_owned(),
                Some(before) => capped(&ask(&["diff", before, id])?, "… more: h1 diff"),
            },
        }
    };
    Ok(Loaded { rows, diff })
}

struct Drag {
    scope: Option<String>,
    from: (f32, f32),
    start: (f32, f32),
}

pub struct All {
    focus: FocusHandle,
    lives: Vec<Live>,
    fronts: Vec<Rc<Front>>,
    places: HashMap<String, (f32, f32)>,
    moved: HashSet<String>,
    look: Look,
    zoom: f32,
    offset: (f32, f32),
    touched: bool,
    terminals: bool,
    chat: bool,
    deep: bool,
    list: bool,
    keys: Keys,
    target: Option<Unit>,
    shown: Option<Shown>,
    /// The h1 program asked for versions.
    h1: String,
    info: String,
    draft: String,
    filter: String,
    talk: ScrollHandle,
    /// The feed is kept at its newest entry.
    follow: bool,
    drag: Option<Drag>,
    canvas_at: Rc<Cell<Bounds<Pixels>>>,
    cell: f32,
    send: mpsc::Sender<(Unit, String, bool)>,
    /// What the send thread reports back: told, or why not.
    told: mpsc::Receiver<String>,
}

impl All {
    pub fn new(h1: String, window: &mut Window, cx: &mut Context<Self>) -> All {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let sample = "MMMMMMMMMMMMMMMMMMMM";
        let measured = window.text_system().shape_line(
            sample.into(),
            px(TEXT_SIZE),
            &plain(sample, font(MONO), 0),
            None,
        );
        let cell = f32::from(measured.width()) / 20.0;
        // Keys leave in order, on their own thread, and what happened
        // comes back the same way: only then is a message sent.
        let (send, outbox) = mpsc::channel::<(Unit, String, bool)>();
        let (report, told) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for ((scope, name), text, enter) in outbox {
                let Some((_, host, token)) = records().into_iter().find(|r| r.0 == scope) else {
                    let _ = report.send(format!("{scope} is gone; {name} was not told"));
                    continue;
                };
                let body = json!({ "name": name, "text": text, "enter": enter });
                match Daemon::at(scope.into(), host, token).ask("send", &body) {
                    Ok(_) if enter => {
                        let _ = report.send(format!("Sent to {name}: {text}"));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = report.send(format!("Could not tell {name}: {e}"));
                    }
                }
            }
        });
        // The picked unit's versions, read away from the window's thread.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let Ok(due) = this.update(cx, |v, _| v.versions_due()) else {
                    break;
                };
                let Some((h1, (scope, name), open, recap)) = due else {
                    continue;
                };
                let unit = (scope.clone(), name.clone());
                let asked = open.clone();
                let loaded = cx
                    .background_executor()
                    .spawn(
                        async move { load_versions(&h1, &scope, &name, asked.as_deref(), recap) },
                    )
                    .await;
                let done = this.update(cx, |v, cx| {
                    v.versions_loaded(&unit, open, recap, loaded);
                    cx.notify();
                });
                if done.is_err() {
                    break;
                }
            }
        })
        .detach();
        // Send results land in the info box as they arrive.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let done = this.update(cx, |v, cx| {
                    let mut any = false;
                    while let Ok(said) = v.told.try_recv() {
                        v.info = said;
                        any = true;
                    }
                    if any {
                        cx.notify();
                    }
                });
                if done.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut round = 0u32;
            loop {
                let Ok(old) = this.read_with(cx, |v, _| v.lives.clone()) else {
                    break;
                };
                let feed = round.is_multiple_of(3);
                round = round.wrapping_add(1);
                let lives = cx
                    .background_executor()
                    .spawn(async move { Live::all(&old, feed) })
                    .await;
                if this
                    .update(cx, |v, cx| {
                        v.lives = lives;
                        v.build();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
            }
        })
        .detach();
        All {
            focus,
            lives: Vec::new(),
            fronts: Vec::new(),
            places: HashMap::new(),
            moved: HashSet::new(),
            look: Look::default(),
            zoom: 1.0,
            offset: (24.0, 60.0),
            touched: false,
            terminals: true,
            chat: true,
            deep: false,
            list: false,
            keys: Keys::View,
            target: None,
            shown: None,
            h1,
            info: String::new(),
            draft: String::new(),
            filter: String::new(),
            talk: ScrollHandle::new(),
            follow: true,
            drag: None,
            canvas_at: Rc::default(),
            cell,
            send,
            told,
        }
    }

    /// The board area not covered by a panel: its left edge, width, height.
    fn room(&self) -> (f32, f32, f32) {
        let view = self.canvas_at.get().size;
        let chat = if self.chat { CHAT + 14.0 } else { 0.0 };
        let list = if self.list { LIST } else { 0.0 };
        (
            list,
            (f32::from(view.width) - chat - list).max(1.0),
            f32::from(view.height).max(1.0),
        )
    }

    fn build(&mut self) {
        if let Some(live) = self.lives.first() {
            self.look = Look::from(&live.theme);
        }
        self.fronts = self
            .lives
            .iter()
            .map(|l| Rc::new(front(l, self.terminals, self.cell)))
            .collect();
        let scopes: HashSet<&str> = self.fronts.iter().map(|f| f.scope.as_str()).collect();
        self.places
            .retain(|scope, _| scopes.contains(scope.as_str()));
        self.moved.retain(|scope| scopes.contains(scope.as_str()));
        let moved: Vec<_> = self
            .fronts
            .iter()
            .filter(|f| self.moved.contains(&f.scope))
            .map(|f| {
                let (x, y) = self.place(f);
                (x, y, f.size.0, f.size.1)
            })
            .collect();
        let free: Vec<_> = self
            .fronts
            .iter()
            .filter(|f| !self.moved.contains(&f.scope))
            .collect();
        let sizes: Vec<_> = free.iter().map(|f| f.size).collect();
        let (_, room_w, room_h) = self.room();
        let (put, held) = pack(&sizes, (room_w, room_h));
        let origin = free_origin(held, &moved);
        for (front, at) in free.iter().zip(put) {
            self.places
                .insert(front.scope.clone(), (at.0 + origin.0, at.1 + origin.1));
        }
        if !self.touched {
            self.fit();
        }
    }

    fn place(&self, front: &Front) -> (f32, f32) {
        self.places.get(&front.scope).copied().unwrap_or_default()
    }

    fn show(&mut self, (x, y, w, h): (f32, f32, f32, f32), most: f32) {
        let (left, vw, vh) = self.room();
        if w < 1.0 || h < 1.0 {
            return;
        }
        self.zoom = ((vw - 48.0) / w).min((vh - 100.0) / h).min(most).max(0.05);
        self.offset = (
            left + (vw - w * self.zoom) / 2.0 - x * self.zoom,
            (vh + 46.0 - h * self.zoom) / 2.0 - y * self.zoom,
        );
    }

    fn fit(&mut self) {
        let mut all: Option<(f32, f32, f32, f32)> = None;
        for f in &self.fronts {
            let (x, y) = self.place(f);
            let (a, b, c, d) = all.unwrap_or((x, y, x + f.size.0, y + f.size.1));
            all = Some((a.min(x), b.min(y), c.max(x + f.size.0), d.max(y + f.size.1)));
        }
        if let Some((a, b, c, d)) = all {
            self.show((a, b, c - a, d - b), 1.0);
        }
    }

    fn zoom_at(&mut self, at: (f32, f32), by: f32) {
        let z = (self.zoom * by).clamp(0.05, 3.0);
        self.offset = (
            at.0 - (at.0 - self.offset.0) * z / self.zoom,
            at.1 - (at.1 - self.offset.1) * z / self.zoom,
        );
        self.zoom = z;
        self.touched = true;
    }

    fn local(&self, p: Point<Pixels>) -> (f32, f32) {
        let (x, y) = x_y(p);
        let (ox, oy) = x_y(self.canvas_at.get().origin);
        (x - ox, y - oy)
    }

    fn hit(&self, at: (f32, f32)) -> Hit {
        let world = (
            (at.0 - self.offset.0) / self.zoom,
            (at.1 - self.offset.1) / self.zoom,
        );
        let inside = |p: (f32, f32), s: (f32, f32)| {
            world.0 >= p.0 && world.0 <= p.0 + s.0 && world.1 >= p.1 && world.1 <= p.1 + s.1
        };
        for (i, f) in self.fronts.iter().enumerate().rev() {
            let origin = self.place(f);
            if !inside(origin, f.size) {
                continue;
            }
            let shift = |p: (f32, f32)| (origin.0 + p.0, origin.1 + p.1);
            if let Some(t) = f.tiles.iter().rposition(|t| inside(shift(t.at), t.size)) {
                return Hit::Tile(i, t);
            }
            if let Some(n) = f.nodes.iter().rposition(|n| inside(shift(n.at), NODE)) {
                return Hit::Node(i, n);
            }
            return Hit::Front(i);
        }
        Hit::Nothing
    }

    /// What to read now, if the panel is open and its copy is old.
    #[allow(clippy::type_complexity)]
    fn versions_due(&mut self) -> Option<(String, Unit, Option<String>, bool)> {
        let Some(target) = self.target.clone() else {
            self.shown = None;
            return None;
        };
        if self.shown.as_ref().is_none_or(|s| s.unit != target) {
            self.shown = Some(Shown::new(target));
        }
        let shown = self.shown.as_mut()?;
        if shown.closed || shown.asked.is_some_and(|t| t.elapsed() < VERSIONS_EVERY) {
            return None;
        }
        shown.asked = Some(Instant::now());
        Some((
            self.h1.clone(),
            shown.unit.clone(),
            shown.open.clone(),
            shown.recap,
        ))
    }

    /// Keep an answer only if the panel still asks the same thing.
    fn versions_loaded(
        &mut self,
        unit: &Unit,
        open: Option<String>,
        recap: bool,
        loaded: Result<Loaded, String>,
    ) {
        let Some(shown) = self.shown.as_mut() else {
            return;
        };
        if &shown.unit != unit || shown.open != open || shown.recap != recap {
            return;
        }
        match loaded {
            Ok(loaded) => {
                shown.rows = loaded.rows;
                shown.diff = loaded.diff;
                shown.error = None;
            }
            Err(e) => shown.error = Some(e),
        }
    }

    fn versions(&self, shown: &Shown, cx: &mut Context<Self>) -> AnyElement {
        let look = self.look;
        let small = |text: String| {
            div()
                .text_size(px(11.0))
                .text_color(rgb(look.muted))
                .child(text)
        };
        let rows = shown.rows.iter().enumerate().map(|(i, row)| {
            let id = row.id.clone();
            let open = shown.open.as_deref() == Some(row.id.as_str());
            div()
                .id(("version", i))
                .flex_none()
                .px_2()
                .py_1()
                .rounded(px(7.0))
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(look.card())))
                .when(open, |d| d.bg(rgb(look.selection)))
                .child(div().truncate().child(row.what.clone()))
                .child(small(format!("{}  {}  {}", row.id, row.when, row.who)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(s) = v.shown.as_mut() {
                        s.open = (s.open.as_deref() != Some(id.as_str())).then(|| id.clone());
                        s.recap = false;
                        s.diff = "reading…".to_owned();
                        s.asked = None;
                        cx.notify();
                    }
                }))
        });
        let restore = (!shown.recap)
            .then(|| shown.open.as_deref().map(restore_line))
            .flatten();
        div()
            .absolute()
            .left(px(if self.list { LIST + 14.0 } else { 14.0 }))
            .bottom(px(14.0))
            .w(px(460.0))
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(16.0))
            .bg(rgb(look.side()))
            .border_1()
            .border_color(rgb(look.line()))
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Versions of {}", shown.unit.1)),
                    )
                    .child(
                        self.button("recap", "Recap")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(s) = v.shown.as_mut() {
                                    s.recap = !s.recap;
                                    s.diff = if s.recap || s.open.is_some() {
                                        "reading…".to_owned()
                                    } else {
                                        String::new()
                                    };
                                    s.asked = None;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(self.button("close-versions", "Close").on_click(cx.listener(
                        |v, _, _, cx| {
                            if let Some(s) = v.shown.as_mut() {
                                s.closed = true;
                                cx.notify();
                            }
                        },
                    ))),
            )
            .when_some(shown.error.clone(), |d, e| d.child(small(e)))
            .when(shown.rows.is_empty() && shown.error.is_none(), |d| {
                d.child(small("no versions yet".to_owned()))
            })
            .child(
                div()
                    .id("versions")
                    .flex()
                    .flex_col()
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when(shown.recap || restore.is_some(), |d| {
                d.child(
                    div()
                        .id("diff")
                        .max_h(px(300.0))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(px(10.0))
                        .bg(rgb(look.card()))
                        .font_family(MONO)
                        .text_size(px(11.0))
                        .child(shown.diff.clone()),
                )
                .when_some(restore, |d, line| {
                    let copied = line.clone();
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().font_family(MONO).child(line))
                            .child(self.button("copy-restore", "Copy").on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copied.clone(),
                                    ));
                                },
                            ))),
                    )
                })
            })
            .into_any_element()
    }

    /// Choose a unit: the info box tells about it and messages go to it.
    fn pick(&mut self, scope: &str, name: &str) {
        self.target = Some((scope.to_owned(), name.to_owned()));
        // Picking again reopens a closed panel.
        if self.shown.as_ref().is_some_and(|s| s.closed) {
            self.shown = None;
        }
        let Some(live) = self.lives.iter().find(|l| l.scope == scope) else {
            return;
        };
        let mut rows = vec![name.to_owned()];
        if let Some(u) = live.list("units").iter().find(|u| u["name"] == name) {
            for key in ["state", "production", "tokens", "attempt", "doing", "note"] {
                match &u[key] {
                    Value::String(s) if !s.is_empty() => rows.push(format!("{key}: {s}")),
                    Value::Number(n) => rows.push(format!("{key}: {n}")),
                    _ => {}
                }
            }
        }
        rows.push(live.scope.clone());
        self.info = rows.join("\n");
    }

    fn press(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let at = self.local(e.position);
        let hit = self.hit(at);
        self.keys = Keys::View;
        let (mut rect, mut grabbed) = (None, None);
        match hit {
            Hit::Tile(i, t) => {
                let front = self.fronts[i].clone();
                let (tile, origin) = (&front.tiles[t], self.place(&front));
                self.pick(&front.scope, &tile.pane.name);
                self.keys = Keys::Terminal((front.scope.clone(), tile.pane.name.clone()));
                rect = Some((
                    origin.0 + tile.at.0,
                    origin.1 + tile.at.1,
                    tile.size.0,
                    tile.size.1,
                ));
                grabbed = Some(front.scope.clone());
            }
            Hit::Node(i, n) => {
                let front = self.fronts[i].clone();
                let (node, origin) = (&front.nodes[n], self.place(&front));
                let unit = node
                    .chips
                    .iter()
                    .find(|c| c.1 == "running")
                    .or(node.chips.first());
                match unit {
                    Some((name, _)) => self.pick(&front.scope, name),
                    None => self.info = format!("{}\n{}", node.title, node.small),
                }
                rect = Some((origin.0 + node.at.0, origin.1 + node.at.1, NODE.0, NODE.1));
                grabbed = Some(front.scope.clone());
            }
            Hit::Front(i) => {
                let front = &self.fronts[i];
                let (x, y) = self.place(front);
                rect = Some((x, y, front.size.0, front.size.1));
                grabbed = Some(front.scope.clone());
            }
            Hit::Nothing => self.info.clear(),
        }
        if e.click_count == 2 {
            self.touched = rect.is_some();
            match rect {
                Some(rect) => self.show(rect, 1.6),
                None => self.fit(),
            }
        } else {
            let start = grabbed
                .as_ref()
                .and_then(|k| self.places.get(k))
                .copied()
                .unwrap_or(self.offset);
            self.drag = Some(Drag {
                scope: grabbed,
                from: at,
                start,
            });
        }
        cx.notify();
    }

    fn pull(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let at = self.local(e.position);
        let Some(drag) = &self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let by = (at.0 - drag.from.0, at.1 - drag.from.1);
        if by.0.hypot(by.1) < 4.0 {
            return;
        }
        match &drag.scope {
            Some(scope) => {
                let to = (
                    drag.start.0 + by.0 / self.zoom,
                    drag.start.1 + by.1 / self.zoom,
                );
                self.places.insert(scope.clone(), to);
                self.moved.insert(scope.clone());
            }
            None => self.offset = (drag.start.0 + by.0, drag.start.1 + by.1),
        }
        self.touched = true;
        cx.notify();
    }

    fn release(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag = None;
    }

    fn wheel(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (dx, dy) = x_y(e.delta.pixel_delta(px(24.0)));
        if e.modifiers.control || e.modifiers.platform {
            let at = self.local(e.position);
            self.zoom_at(at, (dy * 0.006).exp());
        } else {
            self.offset = (self.offset.0 + dx, self.offset.1 + dy);
            self.touched = true;
        }
        cx.notify();
    }

    fn pinch(&mut self, e: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        let at = self.local(e.position);
        self.zoom_at(at, (1.0 + e.delta).max(0.5));
        cx.notify();
    }

    /// Send the draft to the chosen unit, or to the one `@name` picks.
    fn say(&mut self) {
        let mut text = self.draft.trim().to_owned();
        let mut to = self.target.clone();
        if let Some(rest) = text.strip_prefix('@') {
            let (name, said) = match rest.split_once(char::is_whitespace) {
                Some((name, said)) => (name, said.trim()),
                None => (rest, ""),
            };
            if name.is_empty() || said.is_empty() {
                self.info = "Start with @name, then the message.".to_owned();
                return;
            }
            let holds = |l: &&Live| l.panes.iter().any(|p| p.name == name);
            // The chosen run first: two runs may both have a `muse-1`.
            let chosen = to.as_ref().map(|t| t.0.clone());
            let found = self
                .lives
                .iter()
                .filter(|l| Some(&l.scope) == chosen.as_ref())
                .find(holds)
                .or_else(|| self.lives.iter().find(holds));
            match found {
                Some(live) => to = Some((live.scope.clone(), name.to_owned())),
                None => {
                    self.info = format!("No terminal is called {name}.");
                    return;
                }
            }
            text = said.trim().to_owned();
        }
        match to {
            Some(unit) if !text.is_empty() => {
                if !self.lives.iter().any(|l| l.scope == unit.0) {
                    self.info = format!("{} is gone; click a block or start with @name.", unit.1);
                    self.target = None;
                    return;
                }
                match self.send.send((unit.clone(), text.clone(), true)) {
                    Ok(()) => {
                        self.info = format!("Sending to {}: {text}", unit.1);
                        self.target = Some(unit);
                        self.draft.clear();
                        self.follow = true;
                    }
                    Err(_) => {
                        self.info = format!("Could not tell {}: the send thread is gone.", unit.1);
                    }
                }
            }
            None => self.info = "Click a block or start with @name.".to_owned(),
            _ => {}
        }
    }

    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.platform {
            return;
        }
        match self.keys.clone() {
            Keys::View => {
                if k.key.as_str() == "escape" && !k.modifiers.alt && self.deep {
                    self.deep = false;
                } else if matches!(k.key.as_str(), "f" | "escape") && !k.modifiers.alt {
                    self.touched = false;
                    self.fit();
                }
            }
            Keys::Say => match k.key.as_str() {
                "enter" if !k.modifiers.control && !k.modifiers.alt => self.say(),
                "backspace" if !k.modifiers.control && !k.modifiers.alt => {
                    self.draft.pop();
                }
                "escape" if !k.modifiers.control && !k.modifiers.alt => self.keys = Keys::View,
                "v" if k.modifiers.control => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        self.draft.push_str(&text.replace('\n', " "));
                    }
                }
                _ => {
                    if let Some(text) = k
                        .key_char
                        .as_ref()
                        .filter(|_| !k.modifiers.control && !k.modifiers.alt)
                    {
                        self.draft.push_str(text);
                    }
                }
            },
            Keys::Filter => match k.key.as_str() {
                "enter" if !k.modifiers.control && !k.modifiers.alt => {}
                "backspace" if !k.modifiers.control && !k.modifiers.alt => {
                    self.filter.pop();
                }
                "escape" if !k.modifiers.control && !k.modifiers.alt => {
                    self.filter.clear();
                    self.keys = Keys::View;
                }
                "v" if k.modifiers.control => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        self.filter.push_str(&text.replace('\n', " "));
                    }
                }
                _ => {
                    if let Some(text) = k
                        .key_char
                        .as_ref()
                        .filter(|_| !k.modifiers.control && !k.modifiers.alt)
                    {
                        self.filter.push_str(text);
                    }
                }
            },
            Keys::Terminal(unit) => {
                let data = key_bytes(
                    &k.key,
                    k.modifiers.control,
                    k.modifiers.alt,
                    k.modifiers.shift,
                    k.key_char.as_deref(),
                );
                if let Some(data) = data {
                    let _ = self.send.send((unit, data, false));
                }
            }
        }
        cx.notify();
    }

    fn board(&self, cx: &mut Context<Self>) -> AnyElement {
        let (z, offset, look, cell) = (self.zoom, self.offset, self.look, self.cell);
        let at = self.canvas_at.clone();
        let fronts: Vec<(Rc<Front>, (f32, f32))> = self
            .fronts
            .iter()
            .map(|f| (f.clone(), self.place(f)))
            .collect();
        let target = self.target.clone();
        let painted = canvas(
            move |b, _, _| at.set(b),
            move |b, _, window, cx| {
                window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                    paint(
                        window,
                        cx,
                        b,
                        &fronts,
                        target.as_ref(),
                        z,
                        offset,
                        look,
                        cell,
                    );
                });
            },
        )
        .size_full();
        div()
            .size_full()
            .overflow_hidden()
            .on_scroll(cx.listener(Self::wheel))
            .on_pinch(cx.listener(Self::pinch))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_move(cx.listener(Self::pull))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .child(painted)
            .into_any_element()
    }

    fn button(&self, id: &'static str, label: impl Into<SharedString>) -> Stateful<Div> {
        let look = self.look;
        div()
            .id(id)
            .px_3()
            .py_1()
            .rounded(px(7.0))
            .border_1()
            .border_color(rgb(look.line()))
            .bg(rgb(look.card()))
            .cursor_pointer()
            .hover(move |s| s.border_color(rgb(look.muted)))
            .child(label.into())
    }

    fn bar(&self, cx: &mut Context<Self>) -> Div {
        let live: usize = self
            .lives
            .iter()
            .map(|l| l.panes.iter().filter(|p| p.exit.is_none()).count())
            .sum();
        let runs = self.fronts.len();
        div()
            .absolute()
            .left_0()
            .right(px(if self.chat { CHAT + 14.0 } else { 0.0 }))
            .top_0()
            .h(px(46.0))
            .px_4()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Battlefield"))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(self.look.muted))
                            .child(if runs == 0 {
                                "no run is live on this machine".to_owned()
                            } else {
                                format!(
                                    "{runs} live run{} · {live} live terminals",
                                    if runs == 1 { "" } else { "s" }
                                )
                            }),
                    ),
            )
            .child(
                self.button("list", "List")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.list = !v.list;
                        if !v.touched {
                            v.fit();
                        }
                        cx.notify();
                    })),
            )
            .child(
                self.button("terminals", "Terminals")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.terminals = !v.terminals;
                        v.touched = false;
                        v.build();
                        cx.notify();
                    })),
            )
            .child(
                self.button("chat", "Chat")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.chat = !v.chat;
                        if !v.touched {
                            v.fit();
                        }
                        cx.notify();
                    })),
            )
            .child(
                self.button("tidy", "Tidy")
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.moved.clear();
                        v.touched = false;
                        v.build();
                        cx.notify();
                    })),
            )
    }

    fn side(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = self.look;
        let rows = self.fronts.iter().enumerate().map(|(i, f)| {
            let scope = f.scope.clone();
            div()
                .id(("run", i))
                .px_2()
                .py_1()
                .rounded(px(7.0))
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(look.card())))
                .child(div().truncate().child(f.title.clone()))
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(rgb(look.muted))
                        .child(f.counts.clone()),
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(f) = v.fronts.iter().find(|f| f.scope == scope) {
                        let ((x, y), size) = (v.place(f), f.size);
                        v.touched = true;
                        v.show((x, y, size.0, size.1), 1.4);
                        cx.notify();
                    }
                }))
        });
        div()
            .id("side")
            .absolute()
            .left_0()
            .top(px(46.0))
            .bottom_0()
            .w(px(LIST))
            .overflow_y_scroll()
            .p_2()
            .bg(rgb(look.side()))
            .border_r_1()
            .border_color(rgb(look.line()))
            .occlude()
            .children(rows)
            .into_any_element()
    }

    fn feed(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = self.look;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        // (when, who, words, tool, to it, run)
        let mut said: Vec<(i64, String, String, bool, bool, String)> = Vec::new();
        for l in &self.lives {
            for m in &l.feed {
                said.push((
                    m["at"].as_i64().unwrap_or(0),
                    text(&m["who"]),
                    text(&m["text"]),
                    m["tool"] == true,
                    m["to_it"] == true,
                    l.scope.clone(),
                ));
            }
            for e in &l.events {
                let kind = text(&e["kind"]);
                // Who came and went, plus why a run is waiting or not yet done.
                let shown = [
                    "spawn",
                    "spawned",
                    "done",
                    "kia",
                    "killed",
                    "failed",
                    "house",
                    "job",
                    "not_done",
                    "reviewed",
                    "sent_back",
                ];
                if shown.contains(&kind.as_str()) {
                    let detail: String = text(&e["detail"]).chars().take(120).collect();
                    said.push((
                        e["at_ms"].as_i64().unwrap_or(0) / 1000,
                        text(&e["pane"]),
                        format!("{kind} {detail}"),
                        true,
                        false,
                        l.scope.clone(),
                    ));
                }
            }
        }
        said.retain(|(_, who, words, ..)| feed_matches(&self.filter, who, words));
        said.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let from = said.len() - feed_keep(said.len(), self.deep);
        let messages = said.split_off(from).into_iter().enumerate().map(
            |(i, (_, who, words, tool, to_it, scope))| {
                let run = scope.rsplit('/').next().unwrap_or_default().to_owned();
                let head = format!("{}{who} · {run}", if to_it { "to " } else { "" });
                let name = who.clone();
                div()
                    .id(("said", i))
                    .flex_none()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(10.0))
                    .cursor_pointer()
                    .when(tool, |d| {
                        d.border_1()
                            .border_color(rgb(look.line()))
                            .text_size(px(11.0))
                    })
                    .when(!tool, |d| d.bg(rgb(look.card())))
                    .when(to_it, |d| d.bg(rgb(look.selection)).ml(px(40.0)))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(look.muted))
                            .child(head),
                    )
                    .child(words.chars().take(600).collect::<String>())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.deep = false;
                        v.pick(&scope, &name);
                        cx.notify();
                    }))
            },
        );
        if self.follow {
            self.talk.scroll_to_bottom();
        }
        let typing = self.keys == Keys::Say;
        let filtering = self.keys == Keys::Filter;
        let hint = match &self.target {
            Some((_, name)) => format!("Message {name}  (@name picks another)"),
            None => "@name your message".to_owned(),
        };
        div()
            .absolute()
            .when(self.deep, |d| {
                d.left(relative(0.08))
                    .right(relative(0.08))
                    .top(px(30.0))
                    .bottom(px(30.0))
            })
            .when(!self.deep, |d| {
                d.right(px(14.0)).top(px(14.0)).bottom(px(14.0)).w(px(CHAT))
            })
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(16.0))
            .bg(rgb(look.side()))
            .border_1()
            .border_color(rgb(look.line()))
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Live"),
                    )
                    .child(self.button("deep", "Deep focus").on_click(cx.listener(
                        |v, _, window, cx| {
                            v.focus.focus(window, cx);
                            v.deep = !v.deep;
                            cx.notify();
                        },
                    ))),
            )
            .child(
                div()
                    .id("filter")
                    .px_3()
                    .py_2()
                    .rounded(px(10.0))
                    .bg(rgb(look.card()))
                    .border_1()
                    .border_color(rgb(if filtering { look.accent } else { look.line() }))
                    .cursor_text()
                    .when(self.filter.is_empty(), |d| d.text_color(rgb(look.muted)))
                    .child(if self.filter.is_empty() {
                        "Filter by name or words".to_owned()
                    } else {
                        self.filter.clone()
                    })
                    .on_click(cx.listener(|v, _, window, cx| {
                        v.focus.focus(window, cx);
                        v.keys = Keys::Filter;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("feed")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.talk)
                    .on_scroll(cx.listener(|v, e: &ScrollEvent, _, _| {
                        let (_, by) = x_y(e.delta.pixel_delta(px(24.0)));
                        v.follow = feed_follows(
                            v.follow,
                            px(by),
                            v.talk.offset().y,
                            v.talk.max_offset().y,
                        );
                    }))
                    .children(messages),
            )
            .child(
                div()
                    .id("say")
                    .px_3()
                    .py_2()
                    .rounded(px(10.0))
                    .bg(rgb(look.card()))
                    .border_1()
                    .border_color(rgb(if typing { look.accent } else { look.line() }))
                    .cursor_text()
                    .when(self.draft.is_empty(), |d| d.text_color(rgb(look.muted)))
                    .child(if self.draft.is_empty() {
                        hint
                    } else {
                        self.draft.clone()
                    })
                    .on_click(cx.listener(|v, _, window, cx| {
                        v.focus.focus(window, cx);
                        v.keys = Keys::Say;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn paint(
    window: &mut Window,
    cx: &mut App,
    b: Bounds<Pixels>,
    fronts: &[(Rc<Front>, (f32, f32))],
    target: Option<&Unit>,
    z: f32,
    offset: (f32, f32),
    look: Look,
    cell: f32,
) {
    let (ox, oy) = x_y(b.origin);
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    window.paint_quad(fill(b, rgb(look.background)));
    let step = 24.0 * z * if z < 0.4 { 4.0 } else { 1.0 };
    if step > 6.0 {
        let mut x = offset.0.rem_euclid(step);
        while x < w {
            let mut y = offset.1.rem_euclid(step);
            while y < h {
                window.paint_quad(fill(
                    Bounds::new(point(px(ox + x), px(oy + y)), size(px(1.5), px(1.5))),
                    rgb(mix(look.background, look.muted, 0.33)),
                ));
                y += step;
            }
            x += step;
        }
    }
    let ui = font(".SystemUIFont");
    let mut bold = ui.clone();
    bold.weight = FontWeight::SEMIBOLD;
    for (front, origin) in fronts {
        let place = |p: (f32, f32)| {
            point(
                px(ox + offset.0 + (origin.0 + p.0) * z),
                px(oy + offset.1 + (origin.1 + p.1) * z),
            )
        };
        let rect =
            |p: (f32, f32), s: (f32, f32)| Bounds::new(place(p), size(px(s.0 * z), px(s.1 * z)));
        let whole = rect((0.0, 0.0), front.size);
        if !whole.intersects(&b) {
            continue;
        }
        let boxed = |window: &mut Window,
                     r: Bounds<Pixels>,
                     radius: f32,
                     bg: u32,
                     edge: u32,
                     width: f32| {
            window.paint_quad(quad(
                r,
                px(radius * z),
                rgb(bg),
                px(width),
                rgb(edge),
                BorderStyle::Solid,
            ));
        };
        // Words too small to read are left out.
        let words = |window: &mut Window,
                     cx: &mut App,
                     p: (f32, f32),
                     text: &str,
                     size_px: f32,
                     colour: u32,
                     heavy: bool| {
            if size_px * z >= 4.0 {
                let face = if heavy { bold.clone() } else { ui.clone() };
                line(
                    window,
                    cx,
                    place(p),
                    text.to_owned(),
                    size_px * z,
                    plain(text, face, colour),
                    None,
                );
            }
        };
        boxed(window, whole, 14.0, look.side(), look.accent, 2.0);
        words(
            window,
            cx,
            (INSET, 8.0),
            &front.tag,
            11.0,
            look.accent,
            true,
        );
        words(
            window,
            cx,
            (INSET, 21.0),
            &front.title,
            19.0,
            look.foreground,
            true,
        );
        words(
            window,
            cx,
            (INSET, 45.0),
            &front.counts,
            11.0,
            look.muted,
            false,
        );
        for &(a, c, dashed) in &front.links {
            let colour = if dashed { look.accent } else { look.muted };
            let (dx, dy) = (c.0 - a.0, c.1 - a.1);
            let length = dx.hypot(dy);
            if length == 0.0 {
                continue;
            }
            // A dashed line is short pieces with room between, measured
            // along the segment so a diagonal dashes like a straight one.
            let (piece, every) = if dashed {
                (7.0, 13.0)
            } else {
                (length, length)
            };
            let mut at = 0.0;
            while at < length {
                let run = piece.min(length - at);
                let (from, to) = (at / length, (at + run) / length);
                let mut path = PathBuilder::stroke(px(1.5 * z));
                path.move_to(place((a.0 + dx * from, a.1 + dy * from)));
                path.line_to(place((a.0 + dx * to, a.1 + dy * to)));
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgb(colour));
                }
                at += every;
            }
        }
        for node in &front.nodes {
            let edge = node.edge.unwrap_or(look.line());
            boxed(window, rect(node.at, NODE), 12.0, look.card(), edge, 2.0);
            window.with_content_mask(
                Some(ContentMask {
                    bounds: rect(node.at, NODE),
                }),
                |window| {
                    let (x, y) = node.at;
                    words(
                        window,
                        cx,
                        (x + 12.0, y + 9.0),
                        &node.title,
                        15.0,
                        look.foreground,
                        true,
                    );
                    words(
                        window,
                        cx,
                        (x + 12.0, y + 30.0),
                        &node.small,
                        12.0,
                        look.muted,
                        false,
                    );
                    for (i, (name, state)) in node.chips.iter().enumerate() {
                        let at = (
                            x + 12.0 + (i % 2) as f32 * 100.0,
                            y + 50.0 + (i / 2) as f32 * 19.0,
                        );
                        let picked = target.is_some_and(|t| t.0 == front.scope && &t.1 == name);
                        let edge = if picked {
                            look.accent
                        } else {
                            state_colour(state)
                        };
                        boxed(window, rect(at, (96.0, 16.0)), 8.0, look.card(), edge, 1.0);
                        let short = short(name, 14);
                        words(
                            window,
                            cx,
                            (at.0 + 7.0, at.1 + 1.0),
                            &short,
                            11.0,
                            look.foreground,
                            false,
                        );
                    }
                },
            );
        }
        for tile in &front.tiles {
            let whole = rect(tile.at, tile.size);
            if !whole.intersects(&b) {
                continue;
            }
            let colour = state_colour(&tile.class);
            let picked = target.is_some_and(|t| t.0 == front.scope && t.1 == tile.pane.name);
            boxed(window, whole, 10.0, look.background, colour, 0.0);
            window.with_content_mask(Some(ContentMask { bounds: whole }), |window| {
                let (x, y) = tile.at;
                window.paint_quad(fill(
                    rect(tile.at, (tile.size.0, HEAD)),
                    rgb(look.selection),
                ));
                let name = format!("{}  {}", tile.pane.name, tile.house);
                words(
                    window,
                    cx,
                    (x + 6.0, y + 6.0),
                    &name,
                    12.0,
                    look.foreground,
                    true,
                );
                let room = tile.size.0 - cells(&name) as f32 * 7.0 - 24.0;
                let label = short(&tile.label, (room / 6.5).max(0.0) as usize);
                let at = x + tile.size.0 - cells(&label) as f32 * 6.0 - 8.0;
                words(
                    window,
                    cx,
                    (at, y + 7.0),
                    &label,
                    11.0,
                    look.foreground,
                    false,
                );
                terminal(window, cx, tile, place((x + PAD, y + HEAD)), z, cell);
                if tile.class == "kia" || tile.class == "done" {
                    let high = 34.0f32.min(tile.size.1 / 4.0);
                    let top = y + (tile.size.1 - high) / 2.0;
                    window.paint_quad(fill(rect((x, top), (tile.size.0, high)), rgb(colour)));
                    let full = if tile.class == "done" {
                        "done"
                    } else {
                        &tile.pane.note
                    };
                    // Fit inside the tile instead of centring a long note
                    // and letting the mask clip its tail off.
                    let fit = ((tile.size.0 - 8.0) / (high * 0.36)).max(0.0) as usize;
                    let text = short(full, fit);
                    let left = x + (tile.size.0 - cells(&text) as f32 * high * 0.36) / 2.0;
                    words(
                        window,
                        cx,
                        (left.max(x + 4.0), top + high * 0.12),
                        &text,
                        high * 0.65,
                        0xffffff,
                        true,
                    );
                }
            });
            window.paint_quad(quad(
                whole,
                px(10.0 * z),
                gpui::transparent_black(),
                px(if picked { 3.0 } else { 1.5 }),
                rgb(if picked { look.accent } else { colour }),
                BorderStyle::Solid,
            ));
        }
    }
}

/// A terminal's words, or a bar for each when they are too small to read.
fn terminal(
    window: &mut Window,
    cx: &mut App,
    tile: &Tile,
    at: Point<Pixels>,
    z: f32,
    cell_w: f32,
) {
    let (left, top) = x_y(at);
    let (size_px, row_high) = (TEXT_SIZE * z, ROW * z);
    if row_high < 1.4 {
        return;
    }
    let mono = font(MONO);
    let mut heavy = mono.clone();
    heavy.weight = FontWeight::BOLD;
    for (row, runs) in tile.pane.screen.iter().take(tile.rows).enumerate() {
        let y = top + row as f32 * row_high;
        if row_high < 5.5 {
            let mut col = 0;
            for run in runs {
                if col >= tile.cols {
                    break;
                }
                let lead: usize = run
                    .text
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .map(cell)
                    .sum();
                let body = run.text.trim();
                if !body.is_empty() && col + lead < tile.cols {
                    let wide = cells(body).min(tile.cols - col - lead);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(
                                px(left + (col + lead) as f32 * cell_w * z),
                                px(y + row_high * 0.25),
                            ),
                            size(px(wide as f32 * cell_w * z), px(row_high * 0.5)),
                        ),
                        rgb(run.fg.unwrap_or(0x6f6f6f)),
                    ));
                }
                col += cells(&run.text);
            }
            continue;
        }
        let mut text = String::new();
        let mut styled = Vec::new();
        let mut col = 0;
        for run in runs {
            if col >= tile.cols {
                break;
            }
            // A run straddling the tile edge is cut there, not painted whole.
            let piece = clip(&run.text, tile.cols - col);
            if piece.is_empty() {
                break;
            }
            let cut = piece.len() < run.text.len();
            col += cells(&piece);
            text.push_str(&piece);
            styled.push(gpui::TextRun {
                len: piece.len(),
                font: if run.bold {
                    heavy.clone()
                } else {
                    mono.clone()
                },
                color: rgb(run.fg.unwrap_or(0xc9cdd3)).into(),
                background_color: run.bg.map(|c| rgb(c).into()),
                underline: None,
                strikethrough: None,
            });
            if cut {
                break;
            }
        }
        line(
            window,
            cx,
            point(px(left), px(y)),
            text,
            size_px,
            styled,
            Some(cell_w * z),
        );
    }
}

impl Render for All {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .bg(rgb(self.look.background))
            .text_color(rgb(self.look.foreground))
            .text_size(px(13.0))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(self.board(cx))
            .child(self.bar(cx))
            .when(self.list, |d| d.child(self.side(cx)))
            .when(!self.info.is_empty(), |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(if self.list { LIST + 14.0 } else { 14.0 }))
                        .top(px(54.0))
                        .max_w(px(360.0))
                        .px(px(10.0))
                        .py_2()
                        .rounded(px(10.0))
                        .bg(rgb(self.look.side()))
                        .border_1()
                        .border_color(rgb(self.look.accent))
                        .occlude()
                        .child(self.info.clone()),
                )
            })
            .when_some(self.shown.as_ref().filter(|s| !s.closed), |d, shown| {
                d.child(self.versions(shown, cx))
            })
            .when(self.chat, |d| d.child(self.feed(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Live, VersionRow, cells, clip, feed_follows, feed_keep, feed_matches, feed_sticks, front,
        key_bytes, pack, parse_versions, px, restore_line, shelve, short, version_before,
    };
    use crate::daemon::Pane;
    use serde_json::json;
    use std::sync::Arc;

    fn pane(
        id: u64,
        name: &str,
        exit: Option<i64>,
        cols: usize,
        rows: usize,
        used: (usize, usize),
    ) -> Pane {
        Pane {
            id,
            name: name.to_owned(),
            cols,
            rows,
            exit,
            note: String::new(),
            rev: 1,
            quiet: 3,
            age: 60,
            pid: 42,
            command: "/usr/bin/pi".to_owned(),
            screen: Arc::new(Vec::new()),
            used,
        }
    }

    #[test]
    fn parse_versions_reads_h1_log_rows_newest_first() {
        let text = "b2  2026-12-25 04:01:02Z  ada/2  tool edit  src/x.rs\na1  2026-12-25 03:59:00Z  ada/2  start\n";
        assert_eq!(
            parse_versions(text),
            vec![
                VersionRow {
                    id: "b2".to_owned(),
                    when: "2026-12-25 04:01:02Z".to_owned(),
                    who: "ada/2".to_owned(),
                    what: "tool edit  src/x.rs".to_owned(),
                },
                VersionRow {
                    id: "a1".to_owned(),
                    when: "2026-12-25 03:59:00Z".to_owned(),
                    who: "ada/2".to_owned(),
                    what: "start".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn parse_versions_skips_empty_and_malformed_lines() {
        assert!(parse_versions("").is_empty());
        assert!(parse_versions("no versions yet\n").is_empty());
        assert!(parse_versions("\n  \nnot a row\n").is_empty());
        assert!(parse_versions("x  2026-12-25 04:00:00Z  ada  start\n").is_empty());
        assert!(parse_versions("x  2026-12-25 04:00:00Z  ada/no  start\n").is_empty());
    }

    #[test]
    fn version_before_is_the_next_row_down() {
        let rows = parse_versions(
            "c  2026-12-25 04:02:00Z  ada/1  end\nb  2026-12-25 04:01:00Z  ada/1  edit\na  2026-12-25 04:00:00Z  ada/1  start\n",
        );
        assert_eq!(version_before(&rows, "c"), Some("b"));
        assert_eq!(version_before(&rows, "b"), Some("a"));
        assert_eq!(version_before(&rows, "a"), None);
        assert_eq!(version_before(&rows, "missing"), None);
        assert_eq!(restore_line("b"), "h1 restore b");
    }

    #[test]
    fn feed_matches_by_name_or_words_ignoring_case() {
        assert!(feed_matches("", "Ada", "hello"));
        assert!(feed_matches("ada", "Ada", "hello"));
        assert!(feed_matches("HELLO", "Ada", "hello there"));
        assert!(feed_matches("a hello", "Ada", "hello"));
        assert!(!feed_matches("bob", "Ada", "hello"));
        assert!(!feed_matches("ada bob", "Ada", "hello"));
    }

    #[test]
    fn feed_keep_is_all_when_deep_and_last_forty_otherwise() {
        assert_eq!(feed_keep(0, false), 0);
        assert_eq!(feed_keep(39, false), 39);
        assert_eq!(feed_keep(40, false), 40);
        assert_eq!(feed_keep(41, false), 40);
        assert_eq!(feed_keep(0, true), 0);
        assert_eq!(feed_keep(41, true), 41);
        assert_eq!(feed_keep(1000, true), 1000);
    }

    #[test]
    fn feed_sticks_only_from_near_the_bottom() {
        assert!(feed_sticks(px(0.0), px(0.0)));
        assert!(feed_sticks(px(-1000.0), px(1000.0)));
        assert!(feed_sticks(px(-960.0), px(1000.0)));
        assert!(!feed_sticks(px(-959.0), px(1000.0)));
    }

    #[test]
    fn only_the_reader_stops_the_feed_following() {
        let max = px(1000.0);
        // Nothing scrolled: it stays as it was, however far from the end.
        assert!(feed_follows(true, px(0.0), px(-100.0), max));
        // Scrolling back stops it, even from the very end.
        assert!(!feed_follows(true, px(24.0), px(-1000.0), max));
        // Scrolling forward again starts it only near the end.
        assert!(!feed_follows(false, px(-24.0), px(-100.0), max));
        assert!(feed_follows(false, px(-24.0), px(-950.0), max));
    }

    #[test]
    fn shelve_wraps_and_keeps_an_oversize_first_box() {
        assert_eq!(shelve(&[], 100.0), (Vec::new(), (0.0, 0.0)));
        assert_eq!(
            shelve(&[(100.0, 10.0), (100.0, 20.0), (50.0, 5.0)], 228.0),
            (vec![(0.0, 0.0), (128.0, 0.0), (0.0, 48.0)], (228.0, 53.0))
        );
        assert_eq!(
            shelve(&[(300.0, 10.0), (10.0, 10.0)], 100.0),
            (vec![(0.0, 0.0), (0.0, 38.0)], (300.0, 48.0))
        );
    }

    #[test]
    fn pack_picks_the_arrangement_that_fills_the_view() {
        let boxes = [(100.0, 100.0); 4];
        assert_eq!(pack(&[], (16.0, 9.0)), (Vec::new(), (0.0, 0.0)));
        assert_eq!(
            pack(&boxes, (228.0, 228.0)),
            (
                vec![(0.0, 0.0), (128.0, 0.0), (0.0, 128.0), (128.0, 128.0)],
                (228.0, 228.0)
            )
        );
        assert_eq!(
            pack(&boxes, (484.0, 100.0)),
            (
                vec![(0.0, 0.0), (128.0, 0.0), (256.0, 0.0), (384.0, 0.0)],
                (484.0, 100.0)
            )
        );
    }

    #[test]
    fn front_places_a_made_up_run_by_index() {
        let live = Live {
            scope: "/tmp/demo".to_owned(),
            panes: vec![
                pane(1, "a1", None, 80, 24, (40, 10)),
                pane(2, "b1", Some(0), 0, 0, (0, 0)),
            ],
            run: json!({
                "file": "/plans/plan.bp",
                "milestone": {"round": 2},
                "productions": [
                    {"name": "alpha", "kind": "agent", "after": []},
                    {"name": "beta", "kind": "agent", "after": ["alpha"], "decide": true},
                    {"name": "beta", "kind": "agent", "after": ["beta"]},
                    {"name": "gamma", "kind": "agent", "after": ["gamma"]},
                    {"name": "db", "kind": "service", "after": []}
                ],
                "units": [
                    {"name": "a1", "production": "alpha", "state": "running", "pane": 1, "doing": "working", "tokens": 1500},
                    {"name": "b1", "production": "beta", "state": "done", "pane": 2}
                ]
            }),
            events: Vec::new(),
            feed: Vec::new(),
            theme: json!(null),
        };
        let made = front(&live, true, 7.0);
        assert_eq!(made.scope, "/tmp/demo");
        assert_eq!(made.title, "demo · plan.bp");
        assert_eq!(made.tag, "Run · round 2");
        assert_eq!(made.counts, "1 running · 1 done · 1 live terminal");
        assert_eq!(made.size, (532.0, 660.0));
        let titles: Vec<&str> = made.nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, ["alpha", "beta", "beta", "gamma"]);
        let places: Vec<(f32, f32)> = made.nodes.iter().map(|n| n.at).collect();
        assert_eq!(
            places,
            [(16.0, 62.0), (141.0, 212.0), (141.0, 362.0), (266.0, 62.0)]
        );
        let small: Vec<&str> = made.nodes.iter().map(|n| n.small.as_str()).collect();
        assert_eq!(small, ["1 running", "1 done", "1 done", "not started"]);
        assert_eq!(
            made.nodes[0].chips,
            [("a1".to_owned(), "running".to_owned())]
        );
        assert_eq!(made.links.len(), 9);
        assert_eq!(made.links.iter().filter(|link| link.2).count(), 3);
        assert_eq!(made.tiles.len(), 1);
        let tile = &made.tiles[0];
        assert_eq!(tile.at, (16.0, 482.0));
        assert_eq!(tile.size, (292.0, 162.0));
        assert_eq!((tile.cols, tile.rows), (40, 10));
        assert_eq!(tile.class, "running");
        assert_eq!(tile.label, "working · 2k");
        assert_eq!(tile.house, "pi");
        assert!(front(&live, false, 7.0).tiles.is_empty());

        let bare = Live {
            scope: "/tmp/empty".to_owned(),
            panes: vec![pane(3, "old", Some(0), 0, 0, (0, 0))],
            run: json!(null),
            events: Vec::new(),
            feed: Vec::new(),
            theme: json!(null),
        };
        let made = front(&bare, true, 7.0);
        assert_eq!(made.tag, "Terminals");
        assert_eq!(made.counts, "0 live terminals");
        assert_eq!(made.size, (292.0, 123.0));
        assert!(made.nodes.is_empty());
        assert_eq!(made.tiles.len(), 1);
        assert_eq!((made.tiles[0].cols, made.tiles[0].rows), (1, 1));
        assert_eq!(made.tiles[0].size, (19.0, 45.0));
        assert_eq!(made.tiles[0].at, (16.0, 62.0));
    }

    #[test]
    fn wide_and_combining_characters_count_by_cells() {
        assert_eq!(cells("ab"), 2);
        assert_eq!(cells("中文"), 4);
        let accented = format!("e{}", char::from_u32(0x301).unwrap());
        assert_eq!(cells(&accented), 1);
    }

    #[test]
    fn short_cuts_by_cells_and_marks_the_cut() {
        assert_eq!(short("abcdef", 4), "abc…");
        assert_eq!(short("中文中文", 5), "中文…");
        assert_eq!(short("中文", 2), "…");
        assert_eq!(short("ab", 0), "");
        assert_eq!(short("中文", 4), "中文");
    }

    #[test]
    fn clip_cuts_by_cells_without_splitting_a_wide_character() {
        assert_eq!(clip("abcdef", 3), "abc");
        assert_eq!(clip("中文a", 3), "中");
        assert_eq!(clip("中文", 4), "中文");
        let accented = format!("e{}x", char::from_u32(0x301).unwrap());
        assert_eq!(
            clip(&accented, 1),
            format!("e{}", char::from_u32(0x301).unwrap())
        );
        assert_eq!(clip("ab", 0), "");
    }

    #[test]
    fn terminal_keys_encode_modifiers_and_function_keys() {
        let key = |k, c, a, s, t| key_bytes(k, c, a, s, t).unwrap();
        assert_eq!(key("f1", false, false, false, None), "\x1bOP");
        assert_eq!(key("f5", false, false, false, None), "\x1b[15~");
        assert_eq!(key("f12", true, false, false, None), "\x1b[24;5~");
        assert_eq!(key("up", true, false, false, None), "\x1b[1;5A");
        assert_eq!(key("delete", false, true, false, None), "\x1b[3;3~");
        assert_eq!(key("tab", false, false, true, None), "\x1b[Z");
        assert_eq!(key("insert", false, false, false, None), "\x1b[2~");
        assert_eq!(key("b", false, true, false, Some("b")), "\x1bb");
        assert_eq!(key("backspace", false, true, false, None), "\x1b\x7f");
        assert_eq!(key("c", true, false, false, None), "\x03");
        assert_eq!(key("space", true, false, false, Some(" ")), "\0");
        assert_eq!(key("x", false, false, false, Some("x")), "x");
        assert_eq!(key_bytes("f13", false, false, false, None), None);
    }
}
