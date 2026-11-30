//! The one symbol table for a `.bp` file.
//!
//! [`Scope::build`] is the ONLY place the declared names are derived from the AST:
//! the declared variables, the vault labels with each vault's declared `secrets`
//! keys, and the harness labels. `resolve` and `schema` both borrow the same
//! `Scope` instead of re-deriving these lists in each pass.

use std::collections::HashMap;

use crate::ast::{ExprKind, Stmt};

/// Declared names in one file, in declaration order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    /// Labels of `variable` blocks.
    pub variables: Vec<String>,
    /// Labels of `vault` blocks.
    pub vaults: Vec<String>,
    /// Vault label -> declared `secrets` keys (empty: any KEY is allowed).
    pub vault_keys: HashMap<String, Vec<String>>,
    /// Labels of `harness` blocks.
    pub harnesses: Vec<String>,
    /// Labels of `harness` blocks that carry `count`: they stamp `<label>-1 ..`, see `expand`.
    pub replicated: Vec<String>,
}

impl Scope {
    pub fn build(file: &crate::ast::File) -> Scope {
        let mut scope = Scope::default();
        for stmt in &file.stmts {
            let Stmt::Block(block) = stmt else { continue };
            let Some(label) = &block.label else { continue };
            match block.kind.as_str() {
                "variable" => scope.variables.push(label.clone()),
                "vault" => {
                    scope.vaults.push(label.clone());
                    let keys = match block.assign("secrets").map(|a| &a.value.kind) {
                        Some(ExprKind::Map(entries)) => {
                            entries.iter().map(|e| e.key.clone()).collect()
                        }
                        _ => Vec::new(),
                    };
                    scope.vault_keys.insert(label.clone(), keys);
                }
                "harness" => {
                    scope.harnesses.push(label.clone());
                    if block.assign("count").is_some() {
                        scope.replicated.push(label.clone());
                    }
                }
                _ => {}
            }
        }
        scope
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Block, File, Span};

    fn block(kind: &str, label: &str, body: Vec<Stmt>) -> Stmt {
        Stmt::Block(Block {
            kind: kind.to_string(),
            label: Some(label.to_string()),
            body,
            span: Span::default(),
            leading: Vec::new(),
            trailing: None,
        })
    }

    fn file(stmts: Vec<Stmt>) -> File {
        File {
            name: "team.bp".to_string(),
            version: 1,
            stmts,
            tail_comments: Vec::new(),
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn build_collects_names_per_kind_in_declaration_order() {
        let f = file(vec![
            block("variable", "beta", vec![]),
            block("vault", "vault_b", vec![]),
            block("harness", "zeta", vec![]),
            block("provider", "anthropic", vec![]),
            block("variable", "alpha", vec![]),
            block("harness", "alpha_h", vec![]),
            block("vault", "vault_a", vec![]),
            block("variable", "gamma", vec![]),
        ]);
        let scope = Scope::build(&f);
        assert_eq!(scope.variables, names(&["beta", "alpha", "gamma"]));
        assert_eq!(scope.vaults, names(&["vault_b", "vault_a"]));
        assert_eq!(scope.harnesses, names(&["zeta", "alpha_h"]));
    }

}
