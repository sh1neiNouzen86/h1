//! Pure link helpers for the canvas view (M3).
//!
//! A link connects two tiles (data/handoff direction: `from` -> `to`).
//! These functions are pure so they can be unit tested without a browser:
//! dedupe on create, prune when a tile dies, and JSON round-trip.

use serde::{Deserialize, Serialize};

/// One directed link between two tile names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub from: String,
    pub to: String,
}

impl Link {
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
        }
    }

    /// Touches `name` if this link references that tile on either side.
    pub fn touches(&self, name: &str) -> bool {
        self.from == name || self.to == name
    }
}

/// Keep the first occurrence of each (from, to) pair, preserving order.
pub fn dedupe(links: Vec<Link>) -> Vec<Link> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(links.len());
    for l in links {
        if seen.insert((l.from.clone(), l.to.clone())) {
            out.push(l);
        }
    }
    out
}

/// Drop links whose endpoints are not all in `live`.
pub fn prune(links: &[Link], live: &std::collections::HashSet<String>) -> Vec<Link> {
    links
        .iter()
        .filter(|l| live.contains(&l.from) && live.contains(&l.to))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn live(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn dedupe_keeps_first_and_order() {
        let links = vec![
            Link::new("a", "b"),
            Link::new("c", "a"),
            Link::new("a", "b"), // duplicate
        ];
        assert_eq!(
            dedupe(links),
            vec![Link::new("a", "b"), Link::new("c", "a")]
        );
    }

    #[test]
    fn prune_drops_dangling_endpoints() {
        let links = vec![
            Link::new("a", "b"),
            Link::new("b", "gone"),
            Link::new("dead", "a"),
        ];
        let out = prune(&links, &live(&["a", "b"]));
        assert_eq!(out, vec![Link::new("a", "b")]);
    }

    #[test]
    fn link_serializes_and_round_trips() {
        let l = Link::new("agent-1", "agent-2");
        let json = serde_json::to_string(&l).unwrap();
        let back: Link = serde_json::from_str(&json).unwrap();
        assert_eq!(back, l);
        assert!(l.touches("agent-1") && l.touches("agent-2") && !l.touches("x"));
    }
}
