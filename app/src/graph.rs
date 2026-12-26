//! The plan as a graph, laid out from what the daemon says of its run and drawn
//! as `src/canvas.html` draws it: a row for each step of `after`, solid lines
//! for what waits on what, dashed for what can trigger more work. Both views use
//! it; nothing here reads the plan file.

use crate::all::short;
use crate::{line, plain};
use gpui::{
    App, BorderStyle, Bounds, ContentMask, FontWeight, PathBuilder, Pixels, Point, Window, font,
    point, px, quad, rgb, size,
};
use serde_json::Value;

pub const NODE: (f32, f32) = (220.0, 92.0);
const COLUMN: f32 = 250.0;
const LEVEL: f32 = 150.0;
/// Room left of the blocks for the milestone's line back to the start.
const RETURN: f32 = 40.0;

#[derive(Clone)]
pub struct Node {
    pub at: (f32, f32),
    pub title: String,
    pub small: String,
    /// Units of the block: name and state.
    pub chips: Vec<(String, String)>,
    pub edge: Option<u32>,
}

/// A straight piece of a plan's line: from, to, dashed.
pub type Link = ((f32, f32), (f32, f32), bool);

#[derive(Clone)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    pub size: (f32, f32),
}

/// The colours a graph is drawn in.
#[derive(Clone, Copy)]
pub struct Ink {
    pub card: u32,
    /// The edge of a block with no state to show.
    pub edge: u32,
    pub text: u32,
    /// Solid lines and the small words.
    pub muted: u32,
    /// Dashed lines.
    pub trigger: u32,
    pub picked: u32,
}

pub fn state_colour(state: &str) -> u32 {
    match state {
        "running" | "healthy" => 0x2f9e5b,
        "starting" | "unhealthy" | "owner" => 0xc99a2e,
        "done" => 0x3b82c4,
        "kia" | "failed" => 0xd64545,
        _ => 0x2b323d,
    }
}

/// The graph of the agent productions in a daemon's account of its run; a run
/// with none, or no run, gives no blocks.
pub fn layout(run: &Value) -> Graph {
    let list = |name: &str| run[name].as_array().map_or(&[][..], |a| a);
    let agents: Vec<&Value> = list("productions")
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
    let milestone = Some(&run["milestone"]).filter(|m| m.is_object() && !agents.is_empty());
    let left = if milestone.is_some() { RETURN } else { 0.0 };
    let mut at = vec![(0.0, 0.0); agents.len()];
    for (d, row) in rows.iter().enumerate() {
        for (i, &agent) in row.iter().enumerate() {
            let x = left + (i as f32 + (wide - row.len()) as f32 / 2.0) * COLUMN;
            at[agent] = (x, d as f32 * LEVEL);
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
        let units: Vec<&Value> = list("units")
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
                    let asks = u["note"]
                        .as_str()
                        .is_some_and(|n| n.starts_with("waiting on the owner"));
                    let state = if asks {
                        "owner"
                    } else {
                        u["state"].as_str().unwrap_or_default()
                    };
                    (
                        u["name"].as_str().unwrap_or_default().to_owned(),
                        state.to_owned(),
                    )
                })
                .collect(),
            edge: ["failed", "running", "done"]
                .iter()
                .find(|s| n(s) > 0)
                .map(|s| state_colour(s)),
        });
    }
    let mut size = (
        left + wide as f32 * COLUMN,
        if rows.is_empty() {
            0.0
        } else {
            rows.len() as f32 * LEVEL - (LEVEL - NODE.1)
        },
    );
    if let (Some(milestone), Some(&first)) = (milestone, at.first()) {
        let goal = (first.0, rows.len() as f32 * LEVEL);
        nodes.push(Node {
            at: goal,
            title: "milestone".to_owned(),
            small: format!(
                "{} · round {}",
                milestone["question"].as_str().unwrap_or_default(),
                milestone["round"].as_u64().unwrap_or(1),
            ),
            chips: Vec::new(),
            edge: None,
        });
        // Not met: the plan runs another round.
        let (back, low, high) = (left - 30.0, goal.1 + NODE.1 / 2.0, first.1 + NODE.1 / 2.0);
        links.push(((goal.0, low), (back, low), true));
        links.push(((back, low), (back, high), true));
        links.push(((back, high), (first.0, high), true));
        size.1 = goal.1 + NODE.1;
    }
    Graph { nodes, links, size }
}

/// Draw lines and blocks at zoom `z`; `place` puts a point of the graph on the
/// window, `picked` says whose chip is marked.
#[allow(clippy::too_many_arguments)]
pub fn paint(
    window: &mut Window,
    cx: &mut App,
    nodes: &[Node],
    links: &[Link],
    z: f32,
    ink: Ink,
    place: impl Fn((f32, f32)) -> Point<Pixels>,
    picked: impl Fn(&str) -> bool,
) {
    let ui = font(".SystemUIFont");
    let mut bold = ui.clone();
    bold.weight = FontWeight::SEMIBOLD;
    let rect = |p: (f32, f32), s: (f32, f32)| Bounds::new(place(p), size(px(s.0 * z), px(s.1 * z)));
    let boxed = |window: &mut Window, r: Bounds<Pixels>, radius: f32, edge: u32, width: f32| {
        window.paint_quad(quad(
            r,
            px(radius * z),
            rgb(ink.card),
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
    for &(a, c, dashed) in links {
        let colour = if dashed { ink.trigger } else { ink.muted };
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
    for node in nodes {
        let edge = node.edge.unwrap_or(ink.edge);
        boxed(window, rect(node.at, NODE), 12.0, edge, 2.0);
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
                    ink.text,
                    true,
                );
                words(
                    window,
                    cx,
                    (x + 12.0, y + 30.0),
                    &node.small,
                    12.0,
                    ink.muted,
                    false,
                );
                for (i, (name, state)) in node.chips.iter().enumerate() {
                    let at = point(
                        x + 12.0 + (i % 2) as f32 * 100.0,
                        y + 50.0 + (i / 2) as f32 * 19.0,
                    );
                    let edge = if picked(name) {
                        ink.picked
                    } else {
                        state_colour(state)
                    };
                    boxed(window, rect((at.x, at.y), (96.0, 16.0)), 8.0, edge, 1.0);
                    words(
                        window,
                        cx,
                        (at.x + 7.0, at.y + 1.0),
                        &short(name, 14),
                        11.0,
                        ink.text,
                        false,
                    );
                }
            },
        );
    }
}
