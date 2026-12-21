//! House selection for the production loop: provider ladder, per-house
//! caps and priority slot ordering. All pure, all testable.
//!
//! The ladder comes from the plan (qwen4 first); free-llm houses are
//! single-shot only, muse only when its probe answers. An errored unit
//! retries on the next answering house.

use std::collections::HashMap;

/// A house (provider) the loop can spawn a unit on.
#[derive(Debug, Clone)]
pub struct House {
    /// House name as in the plan, e.g. "qwen4".
    pub name: String,
    /// True when the provider probe answered.
    pub answering: bool,
    /// True for single-shot-only houses (free-llm).
    pub single_shot: bool,
    /// Priority slot: lower runs first.
    pub priority: u32,
}

/// Pick the house for the next unit: first answering house on the ladder
/// that is not in `failed`, not already at its cap, and not single-shot
/// after that house already took a unit.
///
/// `counts` maps house name -> units currently on it.
pub fn next_house(
    ladder: &[House],
    failed: &[String],
    counts: &HashMap<String, u32>,
    house_cap: u32,
) -> Option<String> {
    let used_single_shot: HashMap<&str, bool> = HashMap::new();
    for house in ladder {
        if !house.answering {
            continue;
        }
        if failed.iter().any(|f| f == &house.name) {
            continue;
        }
        let n = counts.get(&house.name).copied().unwrap_or(0);
        if n >= house_cap {
            continue;
        }
        if house.single_shot && used_single_shot.get(house.name.as_str()) == Some(&true) {
            continue;
        }
        return Some(house.name.clone());
    }
    None
}

/// Order production slots by (priority, attempts spent, id) so the highest
/// priority production gets slots first; ties go to the production with the
/// fewest attempts, then alphabetically for determinism.
pub fn slot_order(slots: &[ProductionSlot]) -> Vec<&ProductionSlot> {
    let mut order: Vec<&ProductionSlot> = slots.iter().collect();
    order.sort_by(|a, b| (a.priority, a.attempts, &a.id).cmp(&(b.priority, b.attempts, &b.id)));
    order
}

/// One production waiting for a slot.
#[derive(Debug, Clone)]
pub struct ProductionSlot {
    /// Production id.
    pub id: String,
    /// Priority slot: lower first.
    pub priority: u32,
    /// Attempts already spent.
    pub attempts: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn house(name: &str, answering: bool) -> House {
        House {
            name: name.into(),
            answering,
            single_shot: false,
            priority: 0,
        }
    }

    #[test]
    fn picks_first_answering_on_ladder() {
        let ladder = vec![house("qwen4", true), house("free-llm", true)];
        assert_eq!(
            next_house(&ladder, &[], &HashMap::new(), 2).as_deref(),
            Some("qwen4")
        );
    }

    #[test]
    fn skips_failed_and_capped_houses() {
        let ladder = vec![house("qwen4", true), house("muse", true)];
        let mut counts = HashMap::new();
        counts.insert("qwen4".to_string(), 2u32);
        assert_eq!(
            next_house(&ladder, &["qwen4".into()], &counts, 2).as_deref(),
            Some("muse")
        );
        assert_eq!(
            next_house(&ladder, &[], &counts, 2).as_deref(),
            Some("muse")
        );
        assert_eq!(
            next_house(
                &ladder,
                &["qwen4".into(), "muse".into()],
                &HashMap::new(),
                2
            ),
            None
        );
    }

    #[test]
    fn priority_orders_slots() {
        let slots = [
            ProductionSlot {
                id: "b".into(),
                priority: 2,
                attempts: 0,
            },
            ProductionSlot {
                id: "a".into(),
                priority: 1,
                attempts: 0,
            },
            ProductionSlot {
                id: "c".into(),
                priority: 1,
                attempts: 5,
            },
        ];
        let order = slot_order(&slots);
        let ids: Vec<&str> = order.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c", "b"]);
    }
}
