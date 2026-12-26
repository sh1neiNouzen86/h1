//! Standing rules owned by H1, not by an agent's memory. One file in the
//! H1 home is the source of truth; every change appends a history entry
//! with who made it, when, and what it replaced.

use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub id: u64,
    pub text: String,
    /// A gate: this command must pass before a unit counts as done.
    pub check: Option<String>,
}

fn path(home: &Path) -> PathBuf {
    home.join("rules.json")
}

fn read_store(home: &Path) -> Result<Value, String> {
    match fs::read_to_string(path(home)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("rules file: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(json!({"next": 1, "rules": [], "history": []}))
        }
        Err(e) => Err(format!("rules file: {e}")),
    }
}

fn write_store(home: &Path, store: &Value) -> Result<(), String> {
    fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let tmp = home.join("rules.json.tmp");
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path(home)).map_err(|e| e.to_string())
}

fn rule_of(v: &Value) -> Option<Rule> {
    Some(Rule {
        id: v["id"].as_u64()?,
        text: v["text"].as_str()?.to_owned(),
        check: v["check"].as_str().map(str::to_owned),
    })
}

fn snapshot(r: &Rule) -> Value {
    json!({"id": r.id, "text": r.text, "check": r.check})
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Who is changing rules, for the history. Units never reach here:
/// rule changes are refused while H1_UNIT is set.
pub fn who() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "owner".into())
}

/// How a gate's failure starts, as the unit is told it.
pub const UNMET: &str = "standing rule ";

pub fn list(home: &Path) -> Result<Vec<Rule>, String> {
    let store = read_store(home)?;
    let rules = store["rules"]
        .as_array()
        .ok_or("rules file: rules is not a list")?;
    rules
        .iter()
        .map(|v| rule_of(v).ok_or_else(|| "rules file: bad rule".to_owned()))
        .collect()
}

/// The rules with a check. Rules that cannot be read let nothing through.
pub fn gates(home: &Path) -> Vec<Rule> {
    match list(home) {
        Ok(rules) => rules.into_iter().filter(|r| r.check.is_some()).collect(),
        Err(e) => vec![Rule {
            id: 0,
            text: e,
            check: Some("false".into()),
        }],
    }
}

pub fn add(home: &Path, text: &str, check: Option<&str>, who: &str) -> Result<Rule, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("a rule needs text".into());
    }
    let check = check
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    let mut store = read_store(home)?;
    let id = store["next"].as_u64().unwrap_or(1);
    let rule = Rule {
        id,
        text: text.to_owned(),
        check,
    };
    store["next"] = json!(id + 1);
    store["rules"]
        .as_array_mut()
        .ok_or("rules file: rules is not a list")?
        .push(snapshot(&rule));
    store["history"]
        .as_array_mut()
        .ok_or("rules file: history is not a list")?
        .push(json!({
            "action": "add", "id": id, "who": who, "when": now(),
            "replaced": Value::Null, "rule": snapshot(&rule),
        }));
    write_store(home, &store)?;
    Ok(rule)
}

pub fn remove(home: &Path, id: u64, who: &str) -> Result<Rule, String> {
    let mut store = read_store(home)?;
    let rules = store["rules"]
        .as_array_mut()
        .ok_or("rules file: rules is not a list")?;
    let at = rules
        .iter()
        .position(|v| v["id"].as_u64() == Some(id))
        .ok_or_else(|| format!("no rule {id}"))?;
    let gone = rule_of(&rules.remove(at)).ok_or("rules file: bad rule")?;
    store["history"]
        .as_array_mut()
        .ok_or("rules file: history is not a list")?
        .push(json!({
            "action": "rm", "id": id, "who": who, "when": now(),
            "replaced": snapshot(&gone), "rule": Value::Null,
        }));
    write_store(home, &store)?;
    Ok(gone)
}

/// The standing-rules section every unit's brief carries, or empty.
pub fn brief(home: &Path) -> String {
    let rules = match list(home) {
        Ok(rules) => rules,
        Err(e) => return format!("\n\nStanding rules could not be read ({e}). Say so and stop."),
    };
    if rules.is_empty() {
        return String::new();
    }
    let mut text = String::from("\n\nStanding rules (owned by h1, `h1 rule list`):");
    for r in &rules {
        text.push_str(&format!("\n- [{}] {}", r.id, r.text));
        if let Some(check) = &r.check {
            text.push_str(&format!(
                " (gate: `{check}` must pass before you count as done)"
            ));
        }
    }
    text
}
