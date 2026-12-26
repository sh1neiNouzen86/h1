//! Standing rules owned by H1, not by an agent's memory. One file in the
//! H1 home is the source of truth; every change appends a history entry
//! with who made it, when, and what it replaced.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: u64,
    pub text: String,
    /// A gate: this command must pass before a unit counts as done.
    pub check: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Store {
    next: u64,
    rules: Vec<Rule>,
    history: Vec<Change>,
}

#[derive(Serialize, Deserialize)]
struct Change {
    action: String,
    id: u64,
    who: String,
    when: u64,
    replaced: Option<Rule>,
    rule: Option<Rule>,
}

impl Store {
    fn record(&mut self, action: &str, who: &str, replaced: Option<&Rule>, rule: Option<&Rule>) {
        let Some(id) = rule.or(replaced).map(|r| r.id) else {
            return;
        };
        let when = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.history.push(Change {
            action: action.into(),
            id,
            who: who.into(),
            when,
            replaced: replaced.cloned(),
            rule: rule.cloned(),
        });
    }
}

fn path(home: &Path) -> PathBuf {
    home.join("rules.json")
}

/// A second copy of the rules file, to put back if it is damaged.
pub fn backup(home: &Path) -> PathBuf {
    home.join("rules.json.bak")
}

pub fn backup_reads(home: &Path) -> bool {
    fs::read_to_string(backup(home)).is_ok_and(|t| serde_json::from_str::<Store>(&t).is_ok())
}

fn read(home: &Path) -> Result<Store, String> {
    match fs::read_to_string(path(home)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("rules file: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store {
            next: 1,
            rules: Vec::new(),
            history: Vec::new(),
        }),
        Err(e) => Err(format!("rules file: {e}")),
    }
}

fn write(home: &Path, store: &Store) -> Result<(), String> {
    fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let tmp = home.join("rules.json.tmp");
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    fs::write(&tmp, &text).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path(home)).map_err(|e| e.to_string())?;
    // The rules stand without it, so a failure here does not fail the change.
    let _ = fs::write(backup(home), text);
    Ok(())
}

/// Who is changing rules, for the history. Units never reach here:
/// rule changes are refused while H1_UNIT is set.
pub fn who() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "owner".into())
}

pub fn list(home: &Path) -> Result<Vec<Rule>, String> {
    Ok(read(home)?.rules)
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
    let mut store = read(home)?;
    let rule = Rule {
        id: store.next,
        text: text.to_owned(),
        check: check
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned),
    };
    store.next += 1;
    store.rules.push(rule.clone());
    store.record("add", who, None, Some(&rule));
    write(home, &store)?;
    Ok(rule)
}

pub fn remove(home: &Path, id: u64, who: &str) -> Result<Rule, String> {
    let mut store = read(home)?;
    let at = store
        .rules
        .iter()
        .position(|r| r.id == id)
        .ok_or_else(|| format!("no rule {id}"))?;
    let gone = store.rules.remove(at);
    store.record("rm", who, Some(&gone), None);
    write(home, &store)?;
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
