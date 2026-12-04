//! Replicas and conditions: `count` on a `harness` stamps N harnesses, `<label>-1` ..= `<label>-N`,
//! and a false `when` removes the harness (all its replicas) before anything else sees it.
//!
//! This runs on the resolved tree, where `count = var.workers` is already a number, and before the
//! schema pass, so everything after it (check, plan, preview, the run manifest) only ever sees
//! ordinary harness blocks. In a stamped block `${index}` is its 1-based position and `${count}`
//! the number stamped. Both are plain text by the time the schema sees them.
//!
//! Control flow is one counted loop per block, capped at [`MAX_COUNT`]; nothing here recurses
//! except the tree walk of the visitor, whose depth the parser already bounds.

use crate::ast::{Block, CondItem, CondOp, Expr, ExprKind, File, Span, Stmt, StrPart};
use crate::diag::{Diagnostic, Diagnostics};
use crate::refs::Reference;
use crate::visit::{self, Visitor};

/// Most harnesses one block may stamp. A typo like `count = 100000` must not open a plan that big.
pub const MAX_COUNT: u32 = 1000;

/// Applies `when`, then stamps every `harness` block that has `count`; all other statements pass
/// through unchanged.
pub fn expand(mut file: File) -> Result<File, Diagnostics> {
    let prototypes: std::collections::HashMap<String, Block> = file
        .stmts
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::Block(block) if block.kind == "prototype" => {
                block.label.clone().map(|label| (label, block.clone()))
            }
            _ => None,
        })
        .collect();
    let mut diags = Diagnostics::default();
    let mut out = Vec::with_capacity(file.stmts.len());
    let mut dropped: Vec<String> = Vec::new();
    let mut stmts: Vec<Stmt> = Vec::with_capacity(file.stmts.len());
    for stmt in std::mem::take(&mut file.stmts) {
        match stmt {
            Stmt::Block(block) if block.kind == "group" => {
                stmts.extend(
                    group_members(&file.name, block, &mut diags)
                        .into_iter()
                        .map(Stmt::Block),
                );
            }
            Stmt::Block(block) if block.kind == "harness" && block.assign("member").is_some() => {
                let a = block.assign("member").expect("checked");
                diags.push(error(
                    &file.name,
                    a.span,
                    "Unsupported argument",
                    "\"member\" is set by a group for each harness it stamps.".to_owned(),
                    block.label.as_deref().unwrap_or_default(),
                ));
            }
            other => stmts.push(other),
        }
    }
    for stmt in stmts {
        match stmt {
            Stmt::Block(block) if block.kind == "harness" => {
                let label = block.label.clone().unwrap_or_default();
                match keep(&file.name, &block, &label) {
                    Ok(true) => {
                        let prototype =
                            block.assign("prototype").and_then(|a| match &a.value.kind {
                                ExprKind::Str(parts) => {
                                    let mut name = String::new();
                                    for part in parts {
                                        if let StrPart::Lit(text) = part {
                                            name.push_str(text);
                                        } else {
                                            return None;
                                        }
                                    }
                                    prototypes.get(&name)
                                }
                                _ => None,
                            });
                        out.extend(
                            stamp(&file.name, block, prototype, &prototypes, &mut diags)
                                .into_iter()
                                .map(Stmt::Block),
                        );
                    }
                    Ok(false) => dropped.push(label),
                    Err(d) => diags.push(*d),
                }
            }
            other => out.push(other),
        }
    }
    reject_orphans(&file.name, &out, &dropped, &mut diags);
    file.stmts = out;
    if diags.is_empty() {
        Ok(file)
    } else {
        Err(diags)
    }
}

/// True when `name` is a removed harness, or one of the numbered harnesses a removed block would have stamped.
fn removed(name: &str, dropped: &[String]) -> bool {
    dropped.iter().any(|gone| {
        name == gone
            || name
                .strip_prefix(gone.as_str())
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
    })
}

/// A removed harness must not leave a child behind: that child's `parent` would name nothing.
fn reject_orphans(file: &str, stmts: &[Stmt], dropped: &[String], diags: &mut Diagnostics) {
    if dropped.is_empty() {
        return;
    }
    for stmt in stmts {
        let Stmt::Block(block) = stmt else { continue };
        if block.kind == "team" {
            let label = block.label.clone().unwrap_or_default();
            let named = block
                .assign("root")
                .into_iter()
                .chain(block.assign("members"));
            for assign in named {
                let items: Vec<&Expr> = match &assign.value.kind {
                    ExprKind::List(items) => items.iter().collect(),
                    _ => vec![&assign.value],
                };
                for item in items {
                    if let ExprKind::Str(parts) = &item.kind
                        && let [StrPart::Lit(name)] = &parts[..]
                        && removed(name, dropped)
                    {
                        diags.push(
                            Diagnostic::error(
                                file,
                                item.span,
                                "Team names a harness removed by a condition",
                                format!(
                                    "The team {label:?} names {name:?}, which its \"when\" removes."
                                ),
                            )
                            .with_context(format!("team {label:?}"))
                            .with_hint("Remove it from the team, or keep the harness."),
                        );
                    }
                }
            }
            continue;
        }
        if block.kind != "harness" {
            continue;
        }
        let Some(parent) = block.assign("parent") else {
            continue;
        };
        let ExprKind::Str(parts) = &parent.value.kind else {
            continue;
        };
        let [StrPart::Lit(name)] = &parts[..] else {
            continue;
        };
        if removed(name, dropped) {
            let label = block.label.clone().unwrap_or_default();
            diags.push(
                error(
                    file,
                    parent.value.span,
                    "Parent removed by a condition",
                    format!(
                        "The harness {label:?} has parent {name:?}, which its \"when\" removes."
                    ),
                    &label,
                )
                .with_hint("Give this harness the same \"when\", or change its parent."),
            );
        }
    }
}

fn error(file: &str, span: Span, summary: &str, detail: String, label: &str) -> Diagnostic {
    Diagnostic::error(file, span, summary, detail).with_context(format!("harness {label:?}"))
}

/// A whole non-negative number written as a number, or None.
fn whole(expr: &Expr) -> Option<u32> {
    match expr.kind {
        ExprKind::Num(n) if n >= 0.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX) => {
            Some(n as u32)
        }
        _ => None,
    }
}

/// Lifecycle hooks of a prototype and of every prototype it `extends`, nearest first, one per
/// kind. Walked in a loop; a cycle or an unknown target just ends the walk (the schema reports it).
fn inherited_hooks(
    start: Option<&Block>,
    prototypes: &std::collections::HashMap<String, Block>,
) -> Vec<Block> {
    let mut hooks: Vec<Block> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current = start;
    while let Some(proto) = current {
        if !seen.insert(proto.label.clone()) {
            break;
        }
        for stmt in &proto.body {
            if let Stmt::Block(hook) = stmt
                && ["setup", "mount", "unmount"].contains(&hook.kind.as_str())
                && !hooks.iter().any(|h| h.kind == hook.kind)
            {
                hooks.push(hook.clone());
            }
        }
        current = proto
            .assign("extends")
            .and_then(|a| literal(&a.value))
            .and_then(|name| prototypes.get(&name));
    }
    hooks
}

fn stamp(
    file: &str,
    block: Block,
    prototype: Option<&Block>,
    prototypes: &std::collections::HashMap<String, Block>,
    diags: &mut Diagnostics,
) -> Vec<Block> {
    let label = block.label.clone().unwrap_or_default();
    let Some(count_assign) = block.assign("count") else {
        reject_leftovers(file, &block, &label, diags);
        let mut block = block;
        block
            .body
            .retain(|st| !matches!(st, Stmt::Assign(a) if a.key == "when"));
        return vec![block];
    };
    let span = count_assign.value.span;
    let Some(count) = whole(&count_assign.value) else {
        diags.push(
            error(
                file,
                span,
                "Invalid value",
                "\"count\" must be a whole number, written as a number or as var.NAME.".to_owned(),
                &label,
            )
            .with_hint("A variable used as a count needs type = \"number\"."),
        );
        return Vec::new();
    };
    if let Some(max_assign) = block.assign("count_max") {
        match whole(&max_assign.value) {
            Some(max) if count > max => {
                diags.push(error(
                    file,
                    span,
                    "Count above its limit",
                    format!("\"count\" is {count}, above \"count_max\" {max}."),
                    &label,
                ));
                return Vec::new();
            }
            Some(_) => {}
            None => {
                diags.push(error(
                    file,
                    max_assign.value.span,
                    "Invalid value",
                    "\"count_max\" must be a whole number.".to_owned(),
                    &label,
                ));
                return Vec::new();
            }
        }
    }
    if count > MAX_COUNT {
        diags.push(error(
            file,
            span,
            "Count too large",
            format!("\"count\" is {count}; one block stamps at most {MAX_COUNT} harnesses."),
            &label,
        ));
        return Vec::new();
    }
    let mut stamped = Vec::with_capacity(count as usize);
    for index in 1..=count {
        let mut copy = block.clone();
        copy.label = Some(format!("{label}-{index}"));
        copy.body.retain(|st| !matches!(st, Stmt::Assign(a) if matches!(a.key.as_str(), "count" | "count_max" | "when")));
        // Prototype hooks, including those inherited through `extends`, must be copied before
        // stamping so their references use this replica's identity. The nearest one of a kind wins.
        for hook in inherited_hooks(prototype, prototypes) {
            if !copy
                .body
                .iter()
                .any(|stmt| matches!(stmt, Stmt::Block(own) if own.kind == hook.kind))
            {
                copy.body.push(Stmt::Block(hook));
            }
        }
        stamp_templates(&mut copy, index, count);
        stamped.push(copy);
    }
    stamped
}

/// A literal string value, or None.
fn literal(expr: &Expr) -> Option<String> {
    let ExprKind::Str(parts) = &expr.kind else {
        return None;
    };
    let mut out = String::new();
    for part in parts {
        match part {
            StrPart::Lit(text) => out.push_str(text),
            StrPart::Interp(..) => return None,
        }
    }
    Some(out)
}

/// One harness per member of a `group`, labelled `prefix + member`, in member order. Every key of
/// the group except `prefix` and `members` is copied; `member` records the bare name so the schema
/// can fill in `${member}` after the prototype is merged.
fn group_members(file: &str, group: Block, diags: &mut Diagnostics) -> Vec<Block> {
    let label = group.label.clone().unwrap_or_default();
    let fail = |diags: &mut Diagnostics, span: Span, detail: String| {
        diags.push(
            Diagnostic::error(file, span, "Invalid group", detail)
                .with_context(format!("group {label:?}")),
        );
    };
    if group.assign("prototype").is_none() {
        fail(diags, group.span, "A group needs \"prototype\".".to_owned());
        return Vec::new();
    }
    let prefix = match group.assign("prefix") {
        None => String::new(),
        Some(a) => match literal(&a.value) {
            Some(p) => p,
            None => {
                fail(
                    diags,
                    a.span,
                    "\"prefix\" must be a plain string.".to_owned(),
                );
                return Vec::new();
            }
        },
    };
    let members: Vec<(String, Span)> = match group.assign("members").map(|a| (&a.value.kind, a)) {
        Some((ExprKind::List(items), _)) => {
            let mut names = Vec::new();
            for item in items {
                match literal(item) {
                    Some(name) if !name.is_empty() => names.push((name, item.span)),
                    _ => {
                        fail(
                            diags,
                            item.span,
                            "Each member must be a plain, non-empty string.".to_owned(),
                        );
                        return Vec::new();
                    }
                }
            }
            names
        }
        Some((_, a)) => {
            fail(
                diags,
                a.span,
                "\"members\" must be a list of strings.".to_owned(),
            );
            return Vec::new();
        }
        None => {
            fail(diags, group.span, "A group needs \"members\".".to_owned());
            return Vec::new();
        }
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(members.len());
    for (member, span) in members {
        if !seen.insert(member.clone()) {
            fail(
                diags,
                span,
                format!("The member {member:?} is listed twice."),
            );
            continue;
        }
        let mut block = group.clone();
        block.kind = "harness".to_owned();
        block.label = Some(format!("{prefix}{member}"));
        block.body.retain(
            |st| !matches!(st, Stmt::Assign(a) if matches!(a.key.as_str(), "prefix" | "members")),
        );
        block.body.push(Stmt::Assign(crate::ast::Assign {
            key: "member".to_owned(),
            value: Expr {
                kind: ExprKind::Str(vec![StrPart::Lit(member)]),
                span,
            },
            span,
            leading: Vec::new(),
            trailing: None,
        }));
        out.push(block);
    }
    out
}

/// Fill in `${name}`, `${parent}`, `${role}` and `${member}` in a harness after its prototype is
/// merged, then drop the `member` key a group left. `lenient` (for checking a prototype on its own)
/// puts in the reference's own word where the value is not known yet instead of reporting it.
pub(crate) fn substitute_names(file: &str, block: &mut Block, lenient: bool) -> Vec<Diagnostic> {
    let label = block.label.clone().unwrap_or_default();
    let value = |key: &str| block.assign(key).and_then(|a| literal(&a.value));
    let mut names = Names {
        name: Some(label.clone()),
        parent: value("parent"),
        role: value("role"),
        member: value("member"),
        lenient,
        missing: None,
    };
    block
        .body
        .retain(|st| !matches!(st, Stmt::Assign(a) if a.key == "member"));
    visit::walk_block(&mut names, block);
    match names.missing {
        None => Vec::new(),
        Some((word, span)) => {
            let why = match word.as_str() {
                "member" => "it is only set in a harness stamped by a group",
                "parent" => "this harness has no plain-string parent",
                _ => "this harness has no plain-string role",
            };
            vec![error(
                file,
                span,
                "Unknown reference",
                format!("\"${{{word}}}\" has no value here: {why}."),
                &label,
            )]
        }
    }
}

struct Names {
    name: Option<String>,
    parent: Option<String>,
    role: Option<String>,
    member: Option<String>,
    lenient: bool,
    missing: Option<(String, Span)>,
}

impl Visitor for Names {
    fn visit_expr(&mut self, expr: &mut Expr) {
        if let ExprKind::Str(parts) = &mut expr.kind {
            let mut out: Vec<StrPart> = Vec::with_capacity(parts.len());
            for part in std::mem::take(parts) {
                let text = match &part {
                    StrPart::Interp(path, span) => {
                        let (word, found) = match Reference::parse(path) {
                            Ok(Reference::Name) => ("name", self.name.clone()),
                            Ok(Reference::Parent) => ("parent", self.parent.clone()),
                            Ok(Reference::Role) => ("role", self.role.clone()),
                            Ok(Reference::Member) => ("member", self.member.clone()),
                            _ => ("", None),
                        };
                        match found {
                            Some(v) => Some(v),
                            None if word.is_empty() => None,
                            None if self.lenient => Some(word.to_owned()),
                            None => {
                                self.missing.get_or_insert((word.to_owned(), *span));
                                Some(String::new())
                            }
                        }
                    }
                    StrPart::Lit(_) => None,
                };
                match (text, out.last_mut()) {
                    (Some(text), Some(StrPart::Lit(prev))) => prev.push_str(&text),
                    (Some(text), _) => out.push(StrPart::Lit(text)),
                    (None, _) => match (part, out.last_mut()) {
                        (StrPart::Lit(more), Some(StrPart::Lit(prev))) => prev.push_str(&more),
                        (part, _) => out.push(part),
                    },
                }
            }
            *parts = out;
        }
        visit::walk_expr(self, expr);
    }
}

/// Stamp references inside a block before schema validation.
pub(crate) fn stamp_templates(block: &mut Block, index: u32, count: u32) {
    visit::walk_block(&mut Stamp { index, count }, block);
}

/// Puts `${index}` and `${count}` in as text.
struct Stamp {
    index: u32,
    count: u32,
}

impl Visitor for Stamp {
    fn visit_expr(&mut self, expr: &mut Expr) {
        if let ExprKind::Str(parts) = &mut expr.kind {
            let mut out: Vec<StrPart> = Vec::with_capacity(parts.len());
            for part in std::mem::take(parts) {
                let text = match &part {
                    StrPart::Interp(path, _) => match Reference::parse(path) {
                        Ok(Reference::Index) => Some(self.index.to_string()),
                        Ok(Reference::Count) => Some(self.count.to_string()),
                        _ => None,
                    },
                    StrPart::Lit(_) => None,
                };
                match (text, out.last_mut()) {
                    (Some(text), Some(StrPart::Lit(prev))) => prev.push_str(&text),
                    (Some(text), _) => out.push(StrPart::Lit(text)),
                    (None, _) => match (part, out.last_mut()) {
                        (StrPart::Lit(more), Some(StrPart::Lit(prev))) => prev.push_str(&more),
                        (part, _) => out.push(part),
                    },
                }
            }
            *parts = out;
        }
        visit::walk_expr(self, expr);
    }
}

/// Drop every hook step whose `when` is false and strip `when` from the steps that stay. Runs on a
/// harness after stamping, so `${index}` in a step condition is this replica's number. Conditions
/// are static, exactly as on a harness: `var.*`, `defaults.*`, `env.*` and literals.
pub(crate) fn filter_hook_steps(file: &str, block: &mut Block, label: &str) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for stmt in &mut block.body {
        let Stmt::Block(hook) = stmt else { continue };
        if !["setup", "mount", "unmount"].contains(&hook.kind.as_str()) {
            continue;
        }
        let context = format!("{label} > {}", hook.kind);
        hook.body.retain_mut(|step| {
            let Stmt::Block(step) = step else {
                return true;
            };
            match keep(file, step, &context) {
                Ok(true) => {
                    step.body
                        .retain(|st| !matches!(st, Stmt::Assign(a) if a.key == "when"));
                    true
                }
                Ok(false) => false,
                Err(d) => {
                    diags.push(*d);
                    false
                }
            }
        });
    }
    diags
}

/// Whether a harness stays: true without a `when`, else what its condition says.
fn keep(file: &str, block: &Block, label: &str) -> Result<bool, Box<Diagnostic>> {
    let Some(when) = block.assign("when") else {
        return Ok(true);
    };
    let outcome = match &when.value.kind {
        ExprKind::Cond(items) => evaluate(items),
        _ => operand(&when.value).and_then(truth),
    };
    outcome.map_err(|reason| {
        Box::new(error(
            file,
            when.value.span,
            "Invalid condition",
            reason,
            label,
        ))
    })
}

/// A value inside a condition.
#[derive(Debug, Clone, PartialEq)]
enum Val {
    Bool(bool),
    Num(f64),
    Str(String),
}

/// An operand's value. `var.*` and `defaults.*` are already folded in by `resolve`; `env.NAME` is
/// read now, as a string that is empty when the variable is unset.
fn operand(expr: &Expr) -> Result<Val, String> {
    match &expr.kind {
        ExprKind::Bool(b) => Ok(Val::Bool(*b)),
        ExprKind::Num(n) => Ok(Val::Num(*n)),
        ExprKind::Str(parts) if parts.iter().all(|p| matches!(p, StrPart::Lit(_))) => Ok(Val::Str(
            parts
                .iter()
                .map(|p| match p {
                    StrPart::Lit(text) => text.as_str(),
                    StrPart::Interp(..) => "",
                })
                .collect(),
        )),
        ExprKind::Ref(path) => match Reference::parse(path) {
            Ok(Reference::Env(name)) => Ok(Val::Str(std::env::var(name).unwrap_or_default())),
            _ => Err(format!(
                "\"{}\" cannot be used in a condition; use var.NAME or env.NAME.",
                path.join(".")
            )),
        },
        _ => Err("a condition takes references, strings, numbers and true/false.".to_owned()),
    }
}

fn truth(value: Val) -> Result<bool, String> {
    match value {
        Val::Bool(b) => Ok(b),
        Val::Str(s) if s == "true" => Ok(true),
        Val::Str(s) if s == "false" || s.is_empty() => Ok(false),
        Val::Str(s) => Err(format!("{s:?} is not true or false.")),
        Val::Num(_) => Err("a number is not true or false.".to_owned()),
    }
}

fn number(value: Val) -> Result<f64, String> {
    match value {
        Val::Num(n) => Ok(n),
        Val::Str(s) => s
            .trim()
            .parse()
            .map_err(|_| format!("{s:?} is not a number.")),
        Val::Bool(_) => Err("a bool is not a number.".to_owned()),
    }
}

fn equal(a: Val, b: Val) -> Result<bool, String> {
    Ok(match (a, b) {
        (Val::Bool(x), Val::Bool(y)) => x == y,
        (Val::Num(x), Val::Num(y)) => x == y,
        (Val::Str(x), Val::Str(y)) => x == y,
        (Val::Bool(x), Val::Str(s)) | (Val::Str(s), Val::Bool(x)) => x == truth(Val::Str(s))?,
        (Val::Num(x), Val::Str(s)) | (Val::Str(s), Val::Num(x)) => x == number(Val::Str(s))?,
        (Val::Num(_), Val::Bool(_)) | (Val::Bool(_), Val::Num(_)) => {
            return Err("cannot compare a number with a bool.".to_owned());
        }
    })
}

/// Evaluates a postfix condition with one value stack: no recursion, one step per item.
fn evaluate(items: &[CondItem]) -> Result<bool, String> {
    let mut stack: Vec<Val> = Vec::new();
    let broken = || "the condition is not well formed.".to_owned();
    for item in items {
        match item {
            CondItem::Operand(expr) => stack.push(operand(expr)?),
            CondItem::Op(CondOp::Not) => {
                let a = truth(stack.pop().ok_or_else(broken)?)?;
                stack.push(Val::Bool(!a));
            }
            CondItem::Op(op) => {
                let b = stack.pop().ok_or_else(broken)?;
                let a = stack.pop().ok_or_else(broken)?;
                let result = match op {
                    CondOp::Eq => equal(a, b)?,
                    CondOp::Ne => !equal(a, b)?,
                    CondOp::Lt => number(a)? < number(b)?,
                    CondOp::Le => number(a)? <= number(b)?,
                    CondOp::Gt => number(a)? > number(b)?,
                    CondOp::Ge => number(a)? >= number(b)?,
                    CondOp::And => truth(a)? & truth(b)?,
                    CondOp::Or => truth(a)? | truth(b)?,
                    CondOp::Not => unreachable!("handled above"),
                };
                stack.push(Val::Bool(result));
            }
        }
    }
    match (stack.pop(), stack.is_empty()) {
        (Some(last), true) => truth(last),
        _ => Err(broken()),
    }
}

/// `${index}` and `${count}` mean something only in a block that stamps.
struct Leftovers(Option<(String, Span)>);

impl Visitor for Leftovers {
    fn visit_expr(&mut self, expr: &mut Expr) {
        if let ExprKind::Str(parts) = &expr.kind {
            for part in parts {
                if let StrPart::Interp(path, span) = part
                    && matches!(
                        Reference::parse(path),
                        Ok(Reference::Index | Reference::Count)
                    )
                    && self.0.is_none()
                {
                    self.0 = Some((path.join("."), *span));
                }
            }
        }
        visit::walk_expr(self, expr);
    }
}

fn reject_leftovers(file: &str, block: &Block, label: &str, diags: &mut Diagnostics) {
    let mut probe = Leftovers(None);
    let mut copy = block.clone();
    visit::walk_block(&mut probe, &mut copy);
    if let Some((word, span)) = probe.0 {
        diags.push(
            error(
                file,
                span,
                "Reference outside a replicated harness",
                format!("\"${{{word}}}\" is only available in a harness with \"count\"."),
                label,
            )
            .with_hint("Add count = N to this harness, or remove the reference."),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::load::load_str;

    /// A lead, a replicated worker block and a team that owns its whole tree. `worker` goes inside
    /// the worker block, `lead` inside the lead block, `open_extra` inside the lead's `open`.
    fn plan(worker: &str, lead: &str, open_extra: &str) -> String {
        // `${index}` is only legal in a block that stamps.
        let title = if worker.contains("count") {
            r#"title = "w ${index}/${count}""#
        } else {
            ""
        };
        format!(
            r#"battleplan 1
variable "n" {{ type = "number" default = 3 }}
variable "tier" {{ type = "string" default = "light" }}
variable "review" {{ type = "bool" default = false }}
provider "p" {{ type = "anthropic" }}
model "m" {{ provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }}
system_one {{ fallback = "m" }}
harness "lead" {{ kind = "h1" role = "commander" model = "system-one" {lead} open {{ command = ["cat"] {open_extra} }} }}
harness "worker" {{ kind = "h1" role = "worker" parent = "lead" model = "system-one" {worker} open {{ command = ["cat"] {title} }} }}
team "default" {{ root = "lead" }}
"#
        )
    }

    fn load(src: &str, vars: &[(&str, &str)]) -> Result<crate::spec::Spec, String> {
        let vars: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        load_str("x.bp", src, &vars).map_err(|d| {
            d.0.iter()
                .map(|x| format!("{}: {}", x.summary, x.detail))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    fn workers(spec: &crate::spec::Spec) -> Vec<String> {
        spec.harnesses
            .iter()
            .map(|h| h.name.clone())
            .filter(|n| n.starts_with("worker"))
            .collect()
    }

    #[test]
    fn count_stamps_numbered_harnesses_with_index_and_count() {
        // (worker body, --var, expected worker labels)
        type Row<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [&'a str]);
        let rows: [Row; 4] = [
            ("count = 3", &[], &["worker-1", "worker-2", "worker-3"]),
            ("count = var.n", &[("n", "2")], &["worker-1", "worker-2"]),
            ("count = 0", &[], &[]),
            ("count = 2 count_max = 2", &[], &["worker-1", "worker-2"]),
        ];
        for (body, vars, want) in rows {
            let spec = load(&plan(body, "", ""), vars).unwrap_or_else(|e| panic!("{body}: {e}"));
            assert_eq!(workers(&spec), want, "{body}");
            let team = &spec.teams[0].members;
            assert!(
                want.iter().all(|w| team.iter().any(|m| m == w)),
                "the team owns the stamped tree: {team:?}"
            );
            for (i, name) in want.iter().enumerate() {
                let title = spec
                    .harness(name)
                    .unwrap()
                    .open
                    .title
                    .as_ref()
                    .unwrap()
                    .display();
                assert_eq!(title, format!("w {}/{}", i + 1, want.len()), "{name}");
            }
            assert!(
                spec.harness("worker").is_none(),
                "the unstamped label does not exist"
            );
        }
    }

    #[test]
    fn when_keeps_or_removes_a_harness_and_a_replicated_one_goes_whole() {
        let none: &[(&str, &str)] = &[];
        // (condition, --var, worker stays?)  defaults: n = 3, tier = "light", review = false
        type Row<'a> = (&'a str, &'a [(&'a str, &'a str)], bool);
        let rows: [Row; 20] = [
            ("true", none, true),
            ("false", none, false),
            ("var.review", none, false),
            ("var.review", &[("review", "true")], true),
            ("!var.review", none, true),
            ("var.tier == \"full\"", none, false),
            ("var.tier == \"full\"", &[("tier", "full")], true),
            ("var.tier != \"full\"", none, true),
            ("var.n > 2", none, true),
            ("var.n >= 4", none, false),
            ("var.n < 3", none, false),
            ("var.n <= 3", none, true),
            ("var.n == 3", none, true),
            ("!(var.n == 3)", none, false),
            ("var.n > 2 && !var.review", none, true),
            ("var.review || var.n == 3", none, true),
            // && binds tighter than ||, and parentheses override it
            ("true || false && false", none, true),
            ("(true || false) && false", none, false),
            (
                "((var.n > 1) && (var.tier == \"light\")) || var.review",
                none,
                true,
            ),
            ("var.review == false", none, true),
        ];
        for (cond, vars, stays) in rows {
            for body in [format!("when = {cond}"), format!("when = {cond} count = 2")] {
                let spec =
                    load(&plan(&body, "", ""), vars).unwrap_or_else(|e| panic!("{body}: {e}"));
                let want = if !stays {
                    0
                } else if body.contains("count") {
                    2
                } else {
                    1
                };
                assert_eq!(workers(&spec).len(), want, "{body} {vars:?}");
            }
        }
    }

    #[test]
    fn bad_counts_bad_conditions_and_stray_references_are_refused_with_a_reason() {
        // (worker body, lead body, expected words in the error)
        let rows: [(&str, &str, &str); 19] = [
            ("count = 1.5", "", "Invalid value"),
            ("count = \"3\"", "", "Invalid value"),
            ("count = 9 count_max = 5", "", "Count above its limit"),
            ("count = 1001", "", "Count too large"),
            ("count = 2 count_max = \"x\"", "", "Invalid value"),
            ("when = var.tier", "", "is not true or false"),
            ("when = var.n == \"x\"", "", "is not a number"),
            ("when = var.tier < 2", "", "is not a number"),
            (
                "when = true == 1",
                "",
                "cannot compare a number with a bool",
            ),
            ("when = true &&", "", "Expected a value"),
            ("when =", "", "Expected a value"),
            ("when = (true", "", "Unclosed parenthesis"),
            ("when = true )", "", "Expected"),
            ("when = [true]", "", "Expected a value"),
            ("when = var.n ==== 3", "", "Expected a value"),
            (
                "when = harnesses.lead.model == \"x\"",
                "",
                "cannot be used in a condition",
            ),
            ("", "when = var.review", "Parent removed by a condition"),
            ("when = var.review", "", ""),
            ("", "when = var.review", "Team names a harness removed"),
        ];
        for (worker, lead, summary) in rows {
            let result = load(&plan(worker, lead, ""), &[]);
            if summary.is_empty() {
                // a removed leaf harness leaves nothing dangling.
                assert!(result.is_ok(), "{worker} / {lead}: {result:?}");
            } else {
                let err = result.expect_err(worker);
                assert!(err.contains(summary), "{worker} / {lead}: {err}");
            }
        }
        // `${index}` and `${count}` outside a block that stamps are refused, wherever they are.
        let stray = plan("", "", r#"title = "${index}""#);
        assert!(
            load(&stray, &[])
                .expect_err("stray")
                .contains("Reference outside a replicated harness")
        );
        // the paren cap: 32 levels parse, 33 do not.
        let nested =
            |depth: usize| format!("when = {}true{}", "(".repeat(depth), ")".repeat(depth));
        assert!(load(&plan(&nested(32), "", ""), &[]).is_ok());
        assert!(
            load(&plan(&nested(33), "", ""), &[])
                .expect_err("33")
                .contains("Nesting too deep")
        );
        // a reference to a stamped label is accepted when it exists, and refused when it does not.
        let env = |label: &str| {
            plan(
                "count = 2",
                "",
                &format!("env = {{ M = \"${{harnesses.{label}.model}}\" }}"),
            )
        };
        assert!(load(&env("worker-2"), &[]).is_ok());
        assert!(load(&env("worker-3"), &[]).is_err());
    }

    #[test]
    fn conditions_format_canonically_and_idempotently() {
        let rows = [
            ("var.n>2&&!var.review", "var.n > 2 && !var.review"),
            ("( var.n > 2 )", "var.n > 2"),
            (
                "!(var.review||var.tier==\"x\")",
                "!(var.review || var.tier == \"x\")",
            ),
            ("(true||false)&&false", "(true || false) && false"),
            ("true||(false&&false)", "true || false && false"),
            ("((true))", "true"),
        ];
        for (written, canonical) in rows {
            let src = format!("battleplan 1\nharness \"h\" {{\n  when = {written}\n}}\n");
            let once = crate::cli::format_source("x.bp", &src)
                .unwrap_or_else(|e| panic!("{written}: {e}"));
            assert!(
                once.contains(&format!("when = {canonical}\n")),
                "{written} -> {once}"
            );
            assert_eq!(
                crate::cli::format_source("x.bp", &once).unwrap(),
                once,
                "{written} is not stable"
            );
        }
    }
}
