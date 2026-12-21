//! Prototype extraction for `h1 produce FILE.bp`.
//!
//! `load_file` folds `prototype` blocks away (they are templates, not harnesses),
//! so this parses the same `.bp` source once more and pulls each prototype's
//! `open.command` / `open.cwd` as plain strings, to spawn instances with.

use std::collections::HashMap;

use battleplan::ast::{ExprKind, Stmt};

/// The parts of a `prototype` block `h1 produce` needs to spawn an instance.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProtoSpec {
    pub command: Vec<String>,
    pub cwd: Option<String>,
}

fn literal(expr: &battleplan::ast::Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Str(parts) => {
            let mut out = String::new();
            for part in parts {
                match part {
                    battleplan::ast::StrPart::Lit(s) => out.push_str(s),
                    // Interpolations (${env.X} etc.) are not resolvable here.
                    battleplan::ast::StrPart::Interp(..) => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn command_of(block: &battleplan::ast::Block) -> Option<Vec<String>> {
    let open = block.body.iter().find_map(|s| match s {
        Stmt::Block(b) if b.kind == "open" => Some(b),
        _ => None,
    })?;
    let command = open
        .body
        .iter()
        .filter_map(|s| match s {
            Stmt::Assign(a) if a.key == "command" => Some(a),
            _ => None,
        })
        .next()?;
    let items = match &command.value.kind {
        ExprKind::List(items) => items,
        _ => return None,
    };
    let mut out = Vec::new();
    for item in items {
        out.push(literal(item)?);
    }
    Some(out)
}

fn cwd_of(block: &battleplan::ast::Block) -> Option<String> {
    let open = block.body.iter().find_map(|s| match s {
        Stmt::Block(b) if b.kind == "open" => Some(b),
        _ => None,
    })?;
    open.body.iter().find_map(|s| match s {
        Stmt::Assign(a) if a.key == "cwd" => literal(&a.value),
        _ => None,
    })
}

/// Every `prototype` block in the source, keyed by label.
pub(crate) fn prototypes(src: &str) -> anyhow::Result<HashMap<String, ProtoSpec>> {
    let file = battleplan::parser::parse("plan.bp", src).map_err(|d| anyhow::anyhow!("{d}"))?;
    let mut out = HashMap::new();
    for stmt in &file.stmts {
        let Stmt::Block(b) = stmt else { continue };
        if b.kind != "prototype" {
            continue;
        }
        let Some(label) = b.label.clone() else {
            continue;
        };
        out.insert(
            label,
            ProtoSpec {
                command: command_of(b).unwrap_or_default(),
                cwd: cwd_of(b),
            },
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_prototype_command_and_cwd() {
        let src = "battleplan 1\nprototype \"u\" {\n  kind = \"h1\"\n  open {\n    command = [\"sleep\", \"60\"]\n    cwd = \"/tmp\"\n  }\n}\n";
        let map = prototypes(src).unwrap();
        let proto = map.get("u").unwrap();
        assert_eq!(proto.command, vec!["sleep", "60"]);
        assert_eq!(proto.cwd.as_deref(), Some("/tmp"));
    }
}
