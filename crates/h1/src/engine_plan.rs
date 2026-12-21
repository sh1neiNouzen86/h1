//! Minimal .bp plan reader for the engine: `plan NAME { command_center {...};
//! house KEY {...}; objective NAME {...} }`. Tolerant, line-independent scan;
//! the battleplan crate formalizes the grammar later (h1-field). Not a fork.

/// A production house: a model the command center spawns units on.
#[derive(Debug, Clone)]
pub struct House {
    /// House key used by objectives, e.g. "qwen4".
    pub key: String,
    /// Model behind the house.
    pub model: String,
    /// Max concurrent units on this house.
    pub cap: u32,
}

/// An objective (production): a flat unit set until its done-when is met.
#[derive(Debug, Clone)]
pub struct Objective {
    /// Objective name; also the production id prefix.
    pub name: String,
    /// Priority slot: lower runs first.
    pub priority: u32,
    /// Done-when check command; exit 0 = met.
    pub done_when: String,
    /// Worktree the units run in.
    pub worktree: String,
    /// Branch the units commit to locally.
    pub branch: String,
    /// Brief template handed to each unit.
    pub template: String,
    /// Max concurrent units.
    pub max_units: u32,
    /// Max attempts before a NEEDS.
    pub max_attempts: u32,
}

/// One parsed plan.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Plan name.
    pub name: String,
    /// The single command center (exempt from the loop's kill rules).
    pub command_center: String,
    /// Production houses (models with a cap).
    pub houses: Vec<House>,
    /// Objectives (productions) the loop runs.
    pub objectives: Vec<Objective>,
}

/// A raw block from the scan: kind, label, item list.
#[derive(Debug, Clone)]
struct Block {
    kind: String,
    label: String,
    items: Vec<String>,
}

/// Strip `//` comments from one line.
fn strip_comment(line: &str) -> &str {
    line.split("//").next().unwrap_or("").trim()
}

/// Split a block body into items on `;` and `,`, dropping empties.
fn split_items(body: &str) -> Vec<String> {
    body.split([';', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Scan `text` into a flat list of blocks; nested blocks are collected too.
pub fn parse_plan(text: &str) -> Result<Plan, String> {
    let flat = strip_comments(text);
    let mut blocks: Vec<Block> = Vec::new();
    collect_blocks(&flat, &mut blocks)?;
    interpret(blocks)
}

/// Recursively collect every `{ ... }` block into `out`.
fn collect_blocks(text: &str, out: &mut Vec<Block>) -> Result<(), String> {
    let mut pos = 0;
    while let Some(rel) = text[pos..].find('{') {
        let open = pos + rel;
        let close = matching_brace(text, open + 1)?;
        let header = &text[pos..open];
        let body = &text[open + 1..close];
        let mut words = header.split_whitespace();
        let kind = words.next().unwrap_or("").to_string();
        let label = words.next().unwrap_or("").trim_matches('"').to_string();
        let items = split_items(body);
        out.push(Block { kind, label, items });
        collect_blocks(body, out)?;
        pos = close + 1;
    }
    Ok(())
}

/// Remove comment lines/segments so the scanner sees plain structure.
fn strip_comments(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        out.push_str(strip_comment(line));
        out.push('\n');
    }
    out
}

/// Index of the `}` matching the `{` at `open`.
fn matching_brace(text: &str, open: usize) -> Result<usize, String> {
    let bytes = text.as_bytes();
    let mut depth = 1; // already inside the opening brace
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i);
                }
            }
            b'"' => i = skip_string(bytes, i),
            _ => {}
        }
        i += 1;
    }
    Err("unclosed block".into())
}

/// Advance past a quoted string starting at `i`; returns the closing quote.
fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return i,
            _ => i += 1,
        }
    }
    i
}

/// Turn raw blocks into a `Plan`.
fn interpret(blocks: Vec<Block>) -> Result<Plan, String> {
    let mut name = String::new();
    let mut command_center = String::new();
    let mut houses = Vec::new();
    let mut objectives = Vec::new();
    for b in blocks {
        match b.kind.as_str() {
            "plan" => {
                name = b.label.clone();
                for item in &b.items {
                    if let Some(v) = item_value(item, "command_center") {
                        command_center = v;
                    }
                }
                if command_center.is_empty() {
                    // nested `command_center { ... }` flattened into items
                    if let Some(cc) = b.items.iter().find(|i| i.starts_with("command_center")) {
                        let mut words = cc.split_whitespace();
                        words.next();
                        let first = words.next().unwrap_or("");
                        command_center = if first == "{" {
                            "command_center".to_string()
                        } else {
                            first.to_string()
                        };
                    }
                }
            }
            "command_center" => {
                command_center = if b.label.is_empty() {
                    "command_center".to_string()
                } else {
                    b.label.clone()
                };
            }
            "house" => {
                let mut model = b.label.clone();
                let mut cap = 1;
                for item in &b.items {
                    if let Some(v) = item_value(item, "model") {
                        model = v;
                    }
                    if let Some(v) = item_value(item, "cap") {
                        cap = v.parse().map_err(|_| format!("bad cap `{v}`"))?;
                    }
                }
                houses.push(House {
                    key: b.label.clone(),
                    model,
                    cap,
                });
            }
            "objective" => {
                let mut o = Objective {
                    name: b.label.clone(),
                    priority: 0,
                    done_when: String::new(),
                    worktree: String::new(),
                    branch: String::new(),
                    template: String::new(),
                    max_units: 1,
                    max_attempts: 3,
                };
                for item in &b.items {
                    match item_value(item, "priority").as_deref() {
                        Some(v) => o.priority = v.parse().unwrap_or(0),
                        None => {
                            for (key, target) in [
                                ("done_when", &mut o.done_when),
                                ("worktree", &mut o.worktree),
                                ("branch", &mut o.branch),
                                ("template", &mut o.template),
                            ] {
                                if let Some(v) = item_value(item, key) {
                                    *target = v;
                                }
                            }
                            if let Some(v) = item_value(item, "max_units") {
                                o.max_units = v.parse().unwrap_or(1);
                            }
                            if let Some(v) = item_value(item, "max_attempts") {
                                o.max_attempts = v.parse().unwrap_or(3);
                            }
                        }
                    }
                }
                objectives.push(o);
            }
            other => return Err(format!("unknown block `{other}`")),
        }
    }
    Ok(Plan {
        name,
        command_center,
        houses,
        objectives,
    })
}

/// If `item` is `key = value` for `key`, return the value trimmed.
fn item_value(item: &str, key: &str) -> Option<String> {
    let (k, v) = item.split_once('=')?;
    if k.trim() != key {
        return None;
    }
    Some(v.trim().trim_matches('"').to_string())
}

/// Map a parsed plan to engine productions: one per objective.
pub fn plan_to_productions(plan: &Plan) -> Vec<super::engine::Production> {
    use super::engine::Production;
    plan.objectives
        .iter()
        .map(|o| Production {
            id: o.name.clone(),
            done_check: o.done_when.clone(),
            max_units: o.max_units,
            max_attempts: o.max_attempts,
            template: o.template.clone(),
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
plan "h1-rts-20261221" {
  command_center { name, home_zone }
  house qwen4 { model = "qwen4:122b", cap = 4, probe = "ok" }
  house qwen4flash { model = "qwen4-flash", cap = 8, probe = "ok" }
  objective h1-engine {
    priority = 2,
    done_when = check("crates/h1/src/engine.rs"),
    worktree = "~/Projects/h1-canvas-auto",
    branch = "rts-canvas-auto",
    template = "briefs/RESUME-h1-engine-1.md",
    max_units = 1,
    max_attempts = 3,
  }
  objective canvas-integration {
    priority = 1,
    done_when = check("canvas/spawned.log"),
    worktree = "~/Projects/h1-canvas",
    branch = "canvas-spawn",
    template = "briefs/CANVAS.md",
    max_units = 2,
    max_attempts = 2,
  }
}
"#;

    #[test]
    fn parses_plan_shape() {
        let p = parse_plan(SAMPLE).unwrap();
        assert_eq!(p.name, "h1-rts-20261221");
        assert_eq!(p.houses.len(), 2);
        assert_eq!(p.houses[0].cap, 4);
        assert_eq!(p.objectives.len(), 2);
        assert_eq!(p.objectives[0].max_attempts, 3);
    }

    #[test]
    fn commands_and_worktrees_from_plan() {
        let p = parse_plan(SAMPLE).unwrap();
        assert_eq!(p.command_center, "command_center");
        let o = &p.objectives[0];
        assert!(o.done_when.contains("check("));
        assert!(o.worktree.contains("h1-canvas-auto"));
    }

    #[test]
    fn unknown_block_errors() {
        let err = parse_plan("factory y { cap = 1 }").unwrap_err();
        assert!(err.contains("factory"));
    }

    #[test]
    fn productions_from_plan() {
        let p = parse_plan(SAMPLE).unwrap();
        let prods = plan_to_productions(&p);
        assert_eq!(prods.len(), 2);
        assert_eq!(prods[0].id, "h1-engine");
        assert_eq!(prods[1].max_units, 2);
    }
}
