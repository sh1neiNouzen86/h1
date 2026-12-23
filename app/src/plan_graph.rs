//! The battle plan as a graph: pure layout from the plan file text.
//! Drawing is in main.rs; nothing here touches the file.

#[path = "../../src/bp.rs"]
#[allow(dead_code)]
mod bp;

use bp::Value;
use std::collections::HashMap;

pub const NODE_W: f32 = 220.0;
const GAP_X: f32 = 36.0;
const GAP_Y: f32 = 56.0;
const OBSERVER_W: f32 = 248.0;
const OBSERVER_GAP: f32 = 76.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Objective,
    Production,
    Observer,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    /// From a `# next:` line: not built yet, drawn muted.
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub title: String,
    pub lines: Vec<Line>,
    pub kind: Kind,
    /// Whole node from `# next:` lines, drawn with a dashed border.
    pub dashed: bool,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Node {
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arrow {
    pub points: Vec<(f32, f32)>,
    pub label: Option<String>,
    pub label_at: (f32, f32),
    pub dashed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub arrows: Vec<Arrow>,
    pub width: f32,
    pub height: f32,
}

struct Prod {
    name: String,
    after: Vec<String>,
    units: i64,
    decide: bool,
    decide_next: bool,
    queue: Option<i64>,
    queue_next: bool,
}

struct Observer {
    question: Option<String>,
    validate: Option<String>,
    rounds: i64,
    next: bool,
}

fn attr<'a>(block: &'a bp::Block, key: &str) -> Option<&'a Value> {
    block.attrs.iter().find(|a| a.key == key).map(|a| &a.value)
}

fn num(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Num(n)) => Some(*n),
        _ => None,
    }
}

fn text_of(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::List(items)) => items
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        Some(Value::Str(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn title(name: &str) -> String {
    name.replace('_', " ").to_uppercase()
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn quoted(text: &str) -> Option<String> {
    let start = text.find('"')? + 1;
    let end = text[start..].find('"')? + start;
    Some(text[start..end].to_owned())
}

fn next_lines(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let line = line.trim_start();
            line.strip_prefix("# next:")
                .map(|rest| (i + 1, rest.trim().to_owned()))
        })
        .collect()
}

fn observer_from_next(lines: &[(usize, String)]) -> Option<Observer> {
    let start = lines.iter().position(|(_, l)| l.starts_with("observer"))?;
    let mut observer = Observer {
        question: None,
        validate: None,
        rounds: 1,
        next: true,
    };
    for (_, line) in &lines[start + 1..] {
        if line.starts_with('}') {
            break;
        }
        if line.starts_with("question") {
            observer.question = quoted(line);
        } else if line.starts_with("validate") {
            observer.validate = quoted(line);
        } else if line.starts_with("rounds") {
            observer.rounds = line
                .split('=')
                .nth(1)
                .and_then(|v| v.split_whitespace().next())
                .and_then(|v| v.parse().ok())
                .unwrap_or(1);
        }
    }
    Some(observer)
}

fn productions(blocks: &[bp::Block], next: &[(usize, String)]) -> Vec<Prod> {
    let mut starts: Vec<usize> = blocks.iter().map(|b| b.line).collect();
    starts.sort_unstable();
    blocks
        .iter()
        .filter(|b| b.kind == "production")
        .map(|block| {
            let end = starts
                .iter()
                .copied()
                .find(|line| *line > block.line)
                .unwrap_or(usize::MAX);
            let mut prod = Prod {
                name: block.name.clone().unwrap_or_default(),
                after: strings(attr(block, "after")),
                units: num(attr(block, "units")).unwrap_or(1),
                decide: attr(block, "decide").is_some(),
                decide_next: false,
                queue: num(attr(block, "queue")),
                queue_next: false,
            };
            for (line_no, line) in next {
                if *line_no <= block.line || *line_no >= end {
                    continue;
                }
                if line.starts_with("decide") {
                    prod.decide = true;
                    prod.decide_next = true;
                } else if line.starts_with("queue") {
                    prod.queue = line
                        .split('=')
                        .nth(1)
                        .and_then(|v| v.split_whitespace().next())
                        .and_then(|v| v.parse().ok());
                    prod.queue_next = prod.queue.is_some();
                }
            }
            prod
        })
        .collect()
}

fn observer(blocks: &[bp::Block], next: &[(usize, String)]) -> Option<Observer> {
    if let Some(block) = blocks.iter().find(|b| b.kind == "observer") {
        return Some(Observer {
            question: text_of(attr(block, "question")),
            validate: text_of(attr(block, "validate")),
            rounds: num(attr(block, "rounds")).unwrap_or(1),
            next: false,
        });
    }
    observer_from_next(next)
}

fn depths(prods: &[Prod]) -> Vec<usize> {
    let index: HashMap<&str, usize> = prods
        .iter()
        .enumerate()
        .map(|(i, p)| (p.name.as_str(), i))
        .collect();
    let mut depth = vec![0usize; prods.len()];
    for _ in 0..prods.len() {
        let mut changed = false;
        for (i, prod) in prods.iter().enumerate() {
            for after in &prod.after {
                if let Some(parent) = index.get(after.as_str())
                    && *parent != i
                    && depth[i] <= depth[*parent]
                {
                    depth[i] = depth[*parent] + 1;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    depth
}

fn node_height(lines: usize) -> f32 {
    44.0 + lines as f32 * 19.0
}

fn prod_lines(prod: &Prod) -> Vec<Line> {
    let mut lines = vec![Line {
        text: if prod.units == 1 {
            "1 agent".into()
        } else {
            format!("{} agents", prod.units)
        },
        muted: false,
    }];
    if prod.decide {
        lines.push(Line {
            text: "spawn 1, more?".into(),
            muted: prod.decide_next,
        });
    }
    if let Some(queue) = prod.queue {
        lines.push(Line {
            text: format!("queue {queue}"),
            muted: prod.queue_next,
        });
    }
    lines
}

fn elbow(from: &Node, to: &Node) -> Arrow {
    let start = (from.cx(), from.y + from.h);
    let end = (to.cx(), to.y);
    let mid = (start.1 + end.1) / 2.0;
    let points = if (start.0 - end.0).abs() < 0.5 {
        vec![start, end]
    } else {
        vec![start, (start.0, mid), (end.0, mid), end]
    };
    Arrow {
        label_at: (end.0, mid),
        points,
        label: None,
        dashed: false,
    }
}

/// The graph for a plan file, or nothing when it has no productions or
/// does not parse.
pub fn graph(text: &str) -> Option<Graph> {
    let blocks = bp::parse(text).ok()?;
    let next = next_lines(text);
    let prods = productions(&blocks, &next);
    if prods.is_empty() {
        return None;
    }
    let depth = depths(&prods);
    let rows = depth.iter().max().copied().unwrap_or(0) + 1;
    let row_width = |row: usize| {
        let count = depth.iter().filter(|d| **d == row).count() as f32;
        count * NODE_W + (count - 1.0).max(0.0) * GAP_X
    };
    let main_w = (0..rows).map(row_width).fold(NODE_W, f32::max);
    let objective_lines = vec![Line {
        text: "objective".into(),
        muted: false,
    }];
    let mut nodes = vec![Node {
        id: "objective".into(),
        title: "OBJECTIVE".into(),
        h: node_height(objective_lines.len()),
        lines: objective_lines,
        kind: Kind::Objective,
        dashed: false,
        x: (main_w - NODE_W) / 2.0,
        y: 0.0,
        w: NODE_W,
    }];
    let mut y = nodes[0].h + GAP_Y;
    let first_y = y;
    let mut placed: Vec<Option<usize>> = vec![None; prods.len()];
    for row in 0..rows {
        let members: Vec<usize> = (0..prods.len()).filter(|i| depth[*i] == row).collect();
        let row_h = members
            .iter()
            .map(|i| node_height(prod_lines(&prods[*i]).len()))
            .fold(0.0, f32::max);
        let mut x = (main_w - row_width(row)) / 2.0;
        for i in members {
            let lines = prod_lines(&prods[i]);
            placed[i] = Some(nodes.len());
            nodes.push(Node {
                id: prods[i].name.clone(),
                title: title(&prods[i].name),
                h: node_height(lines.len()),
                lines,
                kind: Kind::Production,
                dashed: false,
                x,
                y,
                w: NODE_W,
            });
            x += NODE_W + GAP_X;
        }
        y += row_h + GAP_Y;
    }
    let main_h = y - GAP_Y;
    let by_name: HashMap<&str, usize> = prods
        .iter()
        .enumerate()
        .filter_map(|(i, p)| placed[i].map(|node| (p.name.as_str(), node)))
        .collect();
    let mut arrows = Vec::new();
    for (i, prod) in prods.iter().enumerate() {
        let to = placed[i]?;
        let parents: Vec<usize> = prod
            .after
            .iter()
            .filter_map(|name| by_name.get(name.as_str()).copied())
            .collect();
        if parents.is_empty() {
            arrows.push(elbow(&nodes[0].clone(), &nodes[to].clone()));
        } else {
            for parent in parents {
                arrows.push(elbow(&nodes[parent].clone(), &nodes[to].clone()));
            }
        }
    }
    let mut width = main_w;
    if let Some(observer) = observer(&blocks, &next) {
        let mut lines = Vec::new();
        if let Some(validate) = &observer.validate {
            lines.extend(wrap(validate, 30).into_iter().map(|text| Line {
                text,
                muted: observer.next,
            }));
        }
        if let Some(question) = &observer.question {
            lines.extend(wrap(question, 30).into_iter().map(|text| Line {
                text,
                muted: observer.next,
            }));
        }
        let node = Node {
            id: "observer".into(),
            title: "ORBITAL COMMAND".into(),
            lines,
            kind: Kind::Observer,
            dashed: observer.next,
            x: main_w + OBSERVER_GAP,
            y: first_y,
            w: OBSERVER_W,
            h: (main_h - first_y).max(node_height(3)),
        };
        width = node.x + node.w;
        let last_depth = rows - 1;
        let last = (0..prods.len())
            .rev()
            .find(|i| depth[*i] == last_depth)
            .and_then(|i| placed[i]);
        if let Some(last) = last {
            let from = nodes[last].clone();
            arrows.push(Arrow {
                points: vec![(from.x + from.w, from.cy()), (node.x, from.cy())],
                label: None,
                label_at: ((from.x + from.w + node.x) / 2.0, from.cy()),
                dashed: false,
            });
        }
        if observer.rounds > 1
            && let Some(first) = placed.first().copied().flatten()
        {
            let to = nodes[first].clone();
            let label_at = ((to.x + to.w + node.x) / 2.0, to.cy() - 12.0);
            arrows.push(Arrow {
                points: vec![(node.x, to.cy()), (to.x + to.w, to.cy())],
                label: Some(format!("at most {} rounds", observer.rounds)),
                label_at,
                dashed: observer.next,
            });
        }
        nodes.push(node);
    }
    Some(Graph {
        nodes,
        arrows,
        width,
        height: main_h,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = r##"battleplan 1
variable "objective" {}
production "command_center" { units = 1 brief = "split" }
production "barracks" {
  after = ["command_center"]
  units = 1
  # next: decide { question = "Spawn more?" }
  # next: queue = 5
}
production "factory" { after = ["command_center"] units = 1 }
production "starport" { after = ["command_center"] units = 1 }
production "fusion_core" {
  after = ["barracks", "factory", "starport"]
  units = 2
}
# next: observer {
# next:   question = "Is the milestone met?"
# next:   rounds = 3
# next: }
"##;

    fn node<'a>(graph: &'a Graph, id: &str) -> &'a Node {
        graph.nodes.iter().find(|n| n.id == id).unwrap()
    }

    #[test]
    fn rows_follow_after_depth() {
        let graph = graph(PLAN).unwrap();
        let titles: Vec<&str> = graph.nodes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "OBJECTIVE",
                "COMMAND CENTER",
                "BARRACKS",
                "FACTORY",
                "STARPORT",
                "FUSION CORE",
                "ORBITAL COMMAND"
            ]
        );
        assert!(node(&graph, "objective").y < node(&graph, "command_center").y);
        assert_eq!(node(&graph, "barracks").y, node(&graph, "factory").y);
        assert_eq!(node(&graph, "factory").y, node(&graph, "starport").y);
        assert!(node(&graph, "barracks").x < node(&graph, "factory").x);
        assert!(node(&graph, "factory").x < node(&graph, "starport").x);
        assert!(node(&graph, "fusion_core").y > node(&graph, "barracks").y);
        assert_eq!(
            node(&graph, "fusion_core").cx(),
            node(&graph, "factory").cx()
        );
    }

    #[test]
    fn next_parts_are_muted_and_observer_is_tall_right() {
        let graph = graph(PLAN).unwrap();
        let barracks = node(&graph, "barracks");
        assert_eq!(barracks.lines[0].text, "1 agent");
        assert_eq!(barracks.lines[1].text, "spawn 1, more?");
        assert!(barracks.lines[1].muted);
        assert_eq!(barracks.lines[2].text, "queue 5");
        assert!(barracks.lines[2].muted);
        assert_eq!(node(&graph, "fusion_core").lines[0].text, "2 agents");
        let observer = node(&graph, "observer");
        assert!(observer.dashed);
        assert!(observer.x > node(&graph, "starport").x + NODE_W);
        assert_eq!(observer.y, node(&graph, "command_center").y);
        assert!(observer.y + observer.h >= node(&graph, "fusion_core").y);
        assert!(
            observer
                .lines
                .iter()
                .any(|line| line.text.contains("milestone"))
        );
        assert_eq!(graph.width, observer.x + observer.w);
    }

    #[test]
    fn arrows_connect_objective_after_and_observer() {
        let graph = graph(PLAN).unwrap();
        // objective, 3 into the middle row, 3 into fusion, observer in, return.
        assert_eq!(graph.arrows.len(), 9);
        let labelled: Vec<&Arrow> = graph
            .arrows
            .iter()
            .filter(|arrow| arrow.label.is_some())
            .collect();
        assert_eq!(labelled.len(), 1);
        assert_eq!(labelled[0].label.as_deref(), Some("at most 3 rounds"));
        assert!(labelled[0].dashed);
    }

    #[test]
    fn no_productions_or_bad_text_is_no_graph() {
        assert!(graph("battleplan 1\nhouse \"muse\" { slots = 1 }").is_none());
        assert!(graph("production {").is_none());
        let plain = graph("production \"only\" { units = 3 }").unwrap();
        assert_eq!(plain.nodes.len(), 2);
        assert_eq!(plain.arrows.len(), 1);
    }
}
