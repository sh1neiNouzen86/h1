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
    jobs: Option<String>,
    jobs_next: bool,
    review: Option<String>,
    review_next: bool,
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
    // The bp string styles: double-quoted with escapes, backtick raw.
    let quote = text.chars().next()?;
    let rest = &text[quote.len_utf8()..];
    if quote == '`' {
        let end = rest.find('`')?;
        return Some(rest[..end].to_owned());
    }
    if quote != '"' {
        return None;
    }
    let mut out = String::new();
    let mut chars = rest.chars();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                escaped @ ('"' | '\\') => out.push(escaped),
                _ => return None,
            },
            c => out.push(c),
        }
    }
}

fn keyword<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(word)?;
    // bp idents continue with alphanumerics and `_-.`, so `observerx`,
    // `question-1` and `decide.more` are other words entirely.
    if rest
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    Some(rest.trim_start())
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

fn skip_quoted(text: &str) -> usize {
    let quote = text.chars().next().unwrap();
    let mut chars = text.char_indices();
    chars.next();
    while let Some((at, c)) = chars.next() {
        if quote == '"' && c == '\\' {
            chars.next();
        } else if c == quote {
            return at + c.len_utf8();
        }
    }
    text.len()
}

fn starts_block(line: &str) -> bool {
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        let first = rest.chars().next().unwrap();
        if first == '"' || first == '`' {
            at += skip_quoted(rest);
        } else if first == '=' {
            return false;
        } else if first == '{' {
            return true;
        } else {
            at += first.len_utf8();
        }
    }
    false
}

fn closes_block(segment: &str) -> bool {
    let mut depth = 0usize;
    let mut at = 0;
    while at < segment.len() {
        let rest = &segment[at..];
        let first = rest.chars().next().unwrap();
        if first == '"' || first == '`' {
            at += skip_quoted(rest);
            continue;
        }
        match first {
            '{' => depth += 1,
            '}' if depth == 0 => return true,
            '}' => depth -= 1,
            _ => {}
        }
        at += first.len_utf8();
    }
    false
}

fn observer_attrs(segment: &str, observer: &mut Observer) {
    let mut at = 0;
    while at < segment.len() {
        let rest = &segment[at..];
        let first = rest.chars().next().unwrap();
        if first == '"' || first == '`' {
            at += skip_quoted(rest);
            continue;
        }
        if first.is_alphabetic() || first == '_' {
            let mut advance = None;
            for word in ["question", "validate", "rounds"] {
                if let Some(after) = keyword(rest, word) {
                    if let Some(value) = after.strip_prefix('=') {
                        let value = value.trim_start();
                        match word {
                            "rounds" => {
                                let token: String = value
                                    .chars()
                                    .take_while(|c| c.is_ascii_digit() || matches!(c, '_' | '-'))
                                    .filter(|c| *c != '_')
                                    .collect();
                                observer.rounds = token.parse().unwrap_or(1);
                            }
                            _ if value.starts_with('"') || value.starts_with('`') => {
                                if word == "question" {
                                    observer.question = quoted(value);
                                } else {
                                    observer.validate = quoted(value);
                                }
                            }
                            _ => {}
                        }
                    }
                    advance = Some(word.len());
                    break;
                }
            }
            at += advance.unwrap_or_else(|| {
                rest.chars()
                    .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
                    .map(char::len_utf8)
                    .sum()
            });
            continue;
        }
        at += first.len_utf8();
    }
}

fn observer_from_next(lines: &[(usize, String)]) -> Option<Observer> {
    let start = lines
        .iter()
        .position(|(_, l)| keyword(l, "observer").is_some())?;
    let mut observer = Observer {
        question: None,
        validate: None,
        rounds: 1,
        next: true,
    };
    let after = keyword(&lines[start].1, "observer").unwrap();
    if let Some(open) = after.find('{') {
        let segment = &after[open + 1..];
        observer_attrs(segment, &mut observer);
        if closes_block(segment) {
            return Some(observer);
        }
    }
    let mut previous = lines[start].0;
    for (line_no, line) in &lines[start + 1..] {
        // An unclosed observer ends where its `# next:` lines stop being
        // consecutive, or where a later block begins; attrs past either
        // point belong to that later block, not to this observer.
        if *line_no != previous + 1
            || line.starts_with('}')
            || keyword(line, "decide").is_some()
            || keyword(line, "queue").is_some()
            || keyword(line, "jobs").is_some()
            || keyword(line, "review").is_some()
            || starts_block(line)
        {
            break;
        }
        previous = *line_no;
        observer_attrs(line, &mut observer);
        if closes_block(line) {
            break;
        }
    }
    Some(observer)
}

fn jobs_value(rest: &str) -> Option<String> {
    let value = rest.strip_prefix('=')?.trim().trim_end_matches('}').trim();
    if let Some(quoted) = value.strip_prefix('"') {
        quoted
            .split('"')
            .next()
            .filter(|dir| !dir.is_empty())
            .map(str::to_owned)
    } else {
        value
            .split_whitespace()
            .next()
            .map(|dir| dir.trim_end_matches('}').to_owned())
    }
}

fn review_house(value: Option<&Value>) -> Option<String> {
    let Some(Value::Map(entries)) = value else {
        return None;
    };
    entries
        .iter()
        .find(|(key, _)| key == "house")
        .and_then(|(_, house)| text_of(Some(house)))
        .filter(|house| !house.is_empty())
}

fn review_value(rest: &str) -> Option<String> {
    let table = rest.strip_prefix('=')?.trim().strip_prefix('{')?;
    for (at, _) in table.match_indices("house") {
        let Some(value) = keyword(&table[at..], "house")
            .and_then(|rest| rest.strip_prefix('='))
            .map(str::trim)
        else {
            continue;
        };
        return if value.starts_with('"') || value.starts_with('`') {
            quoted(value).filter(|house| !house.is_empty())
        } else {
            value
                .split_whitespace()
                .next()
                .map(|house| house.trim_end_matches('}').to_owned())
                .filter(|house| !house.is_empty())
        };
    }
    None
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
                jobs: text_of(attr(block, "jobs")),
                jobs_next: false,
                review: review_house(attr(block, "review")),
                review_next: false,
            };
            for (line_no, line) in next {
                if *line_no <= block.line || *line_no >= end {
                    continue;
                }
                if keyword(line, "decide").is_some() {
                    prod.decide = true;
                    prod.decide_next = true;
                } else if let Some(rest) = keyword(line, "queue") {
                    prod.queue = rest
                        .strip_prefix('=')
                        .and_then(|v| v.split_whitespace().next())
                        .and_then(|v| v.trim_end_matches('}').parse().ok());
                    prod.queue_next = prod.queue.is_some();
                } else if let Some(rest) = keyword(line, "jobs") {
                    prod.jobs = jobs_value(rest);
                    prod.jobs_next = prod.jobs.is_some();
                } else if let Some(rest) = keyword(line, "review") {
                    prod.review = review_value(rest);
                    prod.review_next = prod.review.is_some();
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
    let parents: Vec<Vec<usize>> = prods
        .iter()
        .map(|prod| {
            prod.after
                .iter()
                .filter_map(|after| index.get(after.as_str()).copied())
                .collect()
        })
        .collect();
    // Kosaraju: finishing order along the after edges, then components on
    // the reversed edges. A component is one production or a whole cycle;
    // edges inside it (self or cycle) add no depth, so a cycle sits on one
    // row instead of pushing depths up round after round.
    let mut seen = vec![false; prods.len()];
    let mut order = Vec::new();
    for start in 0..prods.len() {
        if seen[start] {
            continue;
        }
        let mut stack = vec![(start, false)];
        while let Some((i, done)) = stack.pop() {
            if done {
                order.push(i);
                continue;
            }
            if seen[i] {
                continue;
            }
            seen[i] = true;
            stack.push((i, true));
            for &parent in &parents[i] {
                if !seen[parent] {
                    stack.push((parent, false));
                }
            }
        }
    }
    let mut children = vec![Vec::new(); prods.len()];
    for (i, parents) in parents.iter().enumerate() {
        for &parent in parents {
            children[parent].push(i);
        }
    }
    let mut component = vec![usize::MAX; prods.len()];
    let mut components = 0;
    for &start in order.iter().rev() {
        if component[start] != usize::MAX {
            continue;
        }
        let mut stack = vec![start];
        component[start] = components;
        while let Some(i) = stack.pop() {
            for &child in &children[i] {
                if component[child] == usize::MAX {
                    component[child] = components;
                    stack.push(child);
                }
            }
        }
        components += 1;
    }
    let mut depth = vec![0usize; components];
    for _ in 0..components {
        let mut changed = false;
        for (i, parents) in parents.iter().enumerate() {
            for &parent in parents {
                if component[parent] != component[i]
                    && depth[component[i]] <= depth[component[parent]]
                {
                    depth[component[i]] = depth[component[parent]] + 1;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    component.iter().map(|&c| depth[c]).collect()
}

fn node_height(lines: usize) -> f32 {
    44.0 + lines as f32 * 19.0
}

fn prod_lines(prod: &Prod) -> Vec<Line> {
    let mut lines = Vec::new();
    match &prod.jobs {
        Some(jobs) if !prod.jobs_next => lines.push(Line {
            text: format!("jobs: {jobs}"),
            muted: false,
        }),
        _ => {
            lines.push(Line {
                text: if prod.units == 1 {
                    "1 agent".into()
                } else {
                    format!("{} agents", prod.units)
                },
                muted: false,
            });
            if let Some(jobs) = &prod.jobs {
                lines.push(Line {
                    text: format!("jobs: {jobs}"),
                    muted: true,
                });
            }
        }
    }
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
    if let Some(review) = &prod.review {
        lines.push(Line {
            text: format!("reviewed by {review}"),
            muted: prod.review_next,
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
    fn jobs_production_shows_folder_without_unit_count() {
        let text = "production \"first\" { jobs = \"briefs\" }\nproduction \"own\" {\n  jobs = \"more briefs\"\n}\nproduction \"later\" { units = 2\n# next: jobs = \"queued\"\n}";
        let graph = graph(text).unwrap();
        let first = node(&graph, "first");
        assert_eq!(first.lines.len(), 1);
        assert_eq!(first.lines[0].text, "jobs: briefs");
        assert!(!first.lines[0].muted);
        let own = node(&graph, "own");
        assert_eq!(own.lines.len(), 1);
        assert_eq!(own.lines[0].text, "jobs: more briefs");
        let later = node(&graph, "later");
        assert_eq!(later.lines[0].text, "2 agents");
        assert_eq!(later.lines[1].text, "jobs: queued");
        assert!(later.lines[1].muted);
    }

    #[test]
    fn review_production_shows_reviewer_house() {
        let text = "production \"first\" { review = { house = \"codex\" question = \"done well?\" } }\nproduction \"later\" { units = 2\n# next: review = { house = \"claude\" question = \"ok?\" }\n}";
        let graph = graph(text).unwrap();
        let first = node(&graph, "first");
        assert_eq!(first.lines[0].text, "1 agent");
        assert_eq!(first.lines[1].text, "reviewed by codex");
        assert!(!first.lines[1].muted);
        let later = node(&graph, "later");
        assert_eq!(later.lines[0].text, "2 agents");
        assert_eq!(later.lines[1].text, "reviewed by claude");
        assert!(later.lines[1].muted);
    }

    #[test]
    fn self_and_cycle_edges_add_no_depth() {
        let text = "production \"root\" { units = 1 }\nproduction \"a\" { after = [\"root\", \"b\"] units = 1 }\nproduction \"b\" { after = [\"a\"] units = 1 }\nproduction \"c\" { after = [\"b\"] units = 1 }\nproduction \"selfish\" { after = [\"selfish\"] units = 1 }\nproduction \"x\" { after = [\"y\"] units = 1 }\nproduction \"y\" { after = [\"x\"] units = 1 }";
        let graph = graph(text).unwrap();
        // The a/b cycle keeps only the edge from root: one row below it.
        assert_eq!(node(&graph, "a").y, node(&graph, "b").y);
        assert!(node(&graph, "a").y > node(&graph, "root").y);
        assert!(node(&graph, "c").y > node(&graph, "b").y);
        // Self and a bare cycle stay on the first row with root.
        assert_eq!(node(&graph, "selfish").y, node(&graph, "root").y);
        assert_eq!(node(&graph, "x").y, node(&graph, "root").y);
        assert_eq!(node(&graph, "y").y, node(&graph, "root").y);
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
    fn next_keywords_do_not_match_longer_words() {
        let text = "production \"a\" { units = 1\n# next: decidedly { }\n# next: queueing = 5\n}\n# next: observerx {\n# next:   question = \"no?\"\n# next: }";
        let graph = graph(text).unwrap();
        assert!(graph.nodes.iter().all(|n| n.id != "observer"));
        assert_eq!(node(&graph, "a").lines.len(), 1);
        let observer = observer_from_next(&next_lines(
            "# next: observer {\n# next:   questionx = \"no?\"\n# next:   validate-1 = \"no\"\n# next:   rounds.more = 9\n# next:   question = `met?` rounds = 2\n# next: }",
        ))
        .unwrap();
        assert_eq!(observer.question.as_deref(), Some("met?"));
        assert_eq!(observer.validate, None);
        assert_eq!(observer.rounds, 2);
    }

    #[test]
    fn unclosed_next_observer_stops_at_later_blocks() {
        let separated = observer_from_next(&next_lines(
            "# next: observer {\n# next:   question = \"early?\"\nproduction \"b\" { units = 1\n# next:   question = \"late?\"\n}",
        ))
        .unwrap();
        assert_eq!(separated.question.as_deref(), Some("early?"));
        let adjacent = observer_from_next(&next_lines(
            "# next: observer { question = \"early?\"\n# next: production \"b\" {\n# next:   question = \"late?\" rounds = 9\n# next: }",
        ))
        .unwrap();
        assert_eq!(adjacent.question.as_deref(), Some("early?"));
        assert_eq!(adjacent.rounds, 1);
        let inline = observer_from_next(&next_lines(
            "# next: observer { question = \"done?\" rounds = 4 }\n# next: question = \"late?\"",
        ))
        .unwrap();
        assert_eq!(inline.question.as_deref(), Some("done?"));
        assert_eq!(inline.rounds, 4);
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
