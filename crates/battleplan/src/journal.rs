//! Durable resource-lifecycle journal: every allocation is recorded in the run
//! directory (`journal.jsonl`) before its side effect happens, and marked after
//! it, so a crash or kill leaves an unfinished record that `reconcile_run` can find.
//!
//! Append-only JSONL, one full record snapshot per line. `load` folds the lines
//! in order, keeping the latest snapshot per id and skipping corrupt lines, so
//! the file stays readable even if a write was torn mid-line.
//!
//! Wired into the lifecycle hooks: `hooks::setup` journals each `alloc` claim
//! before its side effect (`begin`, then `mark` to `allocating`/`prepared`),
//! and `up`/`down` drive it through `mark_all`, `sweep_unrecorded` and
//! `close_journal`; `reconcile_run` finds unfinished records after a crash.
//!
//! States, in lifecycle order: pending, allocating, prepared, starting, running,
//! stopping, released. `rolling_back` is the failure path out of any
//! non-terminal state, back toward `released`.
//!
//! Uses only std, serde, and serde_json (already a dependency of this crate).

use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Allocating,
    Prepared,
    Starting,
    Running,
    Stopping,
    RollingBack,
    Released,
}

impl State {
    pub fn is_terminal(&self) -> bool {
        matches!(self, State::Released)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            State::Pending => "pending",
            State::Allocating => "allocating",
            State::Prepared => "prepared",
            State::Starting => "starting",
            State::Running => "running",
            State::Stopping => "stopping",
            State::RollingBack => "rolling_back",
            State::Released => "released",
        }
    }

    pub fn parse(s: &str) -> Result<State, String> {
        match s {
            "pending" => Ok(State::Pending),
            "allocating" => Ok(State::Allocating),
            "prepared" => Ok(State::Prepared),
            "starting" => Ok(State::Starting),
            "running" => Ok(State::Running),
            "stopping" => Ok(State::Stopping),
            "rolling_back" => Ok(State::RollingBack),
            "released" => Ok(State::Released),
            other => Err(format!("unknown journal state: {other}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub id: String,
    pub run: String,
    pub kind: String,
    pub value: String,
    pub state: State,
    pub created_unix: u64,
    pub updated_unix: u64,
}

pub fn journal_path(dir: &Path) -> PathBuf {
    dir.join("journal.jsonl")
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Latest snapshot per id, in first-seen order. Missing file loads as empty;
/// corrupt lines are skipped, never fatal.
pub fn load(dir: &Path) -> Vec<Record> {
    let Ok(file) = fs::File::open(journal_path(dir)) else {
        return Vec::new();
    };
    let mut records: Vec<Record> = Vec::new();
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            continue;
        };
        let Ok(record) = serde_json::from_str::<Record>(&line) else {
            continue;
        };
        if let Some(existing) = records.iter_mut().find(|r| r.id == record.id) {
            *existing = record;
        } else {
            records.push(record);
        }
    }
    records
}

/// Append one record snapshot. Creates the run directory and the file.
pub fn append(dir: &Path, record: &Record) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal_path(dir))?;
    let text =
        serde_json::to_string(record).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writeln!(file, "{text}")?;
    file.sync_all()
}

/// Record a resource in `pending` before any side effect for it runs. The id
/// embeds run, kind, value and a nanosecond timestamp, so two begins of the
/// same resource are distinct records.
pub fn begin(dir: &Path, run: &str, kind: &str, value: &str) -> io::Result<Record> {
    let now = now_unix();
    let record = Record {
        id: format!("{}:{}:{}:{}", run, kind, value, now_nanos()),
        run: run.to_string(),
        kind: kind.to_string(),
        value: value.to_string(),
        state: State::Pending,
        created_unix: now,
        updated_unix: now,
    };
    append(dir, &record)?;
    Ok(record)
}

/// Mark a record as having reached `state` after its side effect. Appends a
/// new snapshot; a mark to the state the record already holds is a no-op and
/// appends nothing. Returns `None` when no record has that id.
pub fn mark(dir: &Path, id: &str, state: State) -> io::Result<Option<Record>> {
    let records = load(dir);
    let Some(existing) = records.iter().find(|r| r.id == id) else {
        return Ok(None);
    };
    if existing.state == state {
        return Ok(Some(existing.clone()));
    }
    let updated = Record {
        state,
        updated_unix: now_unix(),
        ..existing.clone()
    };
    append(dir, &updated)?;
    Ok(Some(updated))
}

/// Fill in a record's value once its side effect has made it known: a process id is known only
/// after the spawn that the record was journalled before. Appends a new snapshot with the same id
/// and state. Returns `None` when no record has that id.
pub fn set_value(dir: &Path, id: &str, value: &str) -> io::Result<Option<Record>> {
    let records = load(dir);
    let Some(existing) = records.iter().find(|r| r.id == id) else {
        return Ok(None);
    };
    let updated = Record {
        value: value.to_string(),
        updated_unix: now_unix(),
        ..existing.clone()
    };
    append(dir, &updated)?;
    Ok(Some(updated))
}

/// Alias for `mark`, for callers that think in transitions.
pub fn transition(dir: &Path, id: &str, state: State) -> io::Result<Option<Record>> {
    mark(dir, id, state)
}

/// Mark a record `released`. Idempotent: the second call for an already
/// released record appends nothing and returns `false`; an unknown id also
/// returns `false`. Returns `true` only when this call newly released it.
pub fn release(dir: &Path, id: &str) -> io::Result<bool> {
    let records = load(dir);
    let Some(existing) = records.iter().find(|r| r.id == id) else {
        return Ok(false);
    };
    if existing.state == State::Released {
        return Ok(false);
    }
    mark(dir, id, State::Released)?;
    Ok(true)
}

/// Every record that is not `released`: pending, allocating, prepared,
/// starting, running, stopping, or rolling back. A record left in any of
/// these states after a crash is unfinished work to finish or roll back.
pub fn reconcile(dir: &Path) -> Vec<Record> {
    load(dir)
        .into_iter()
        .filter(|r| !r.state.is_terminal())
        .collect()
}

/// Unreleased records for one run only, reusing `reconcile`.
pub fn reconcile_run(dir: &Path, run: &str) -> Vec<Record> {
    reconcile(dir)
        .into_iter()
        .filter(|r| r.run.as_str() == run)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    #[test]
    fn begin_append_reconcile_and_mark() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).is_empty());
        assert!(reconcile(dir.path()).is_empty());
        let rec = begin(dir.path(), "run1", "tmp", "/tmp/x").unwrap();
        assert_eq!(rec.state, State::Pending);
        assert_eq!(rec.run, "run1");
        assert_eq!(rec.kind, "tmp");
        assert_eq!(rec.value, "/tmp/x");
        assert!(rec.created_unix > 0);
        assert_eq!(journal_path(dir.path()), dir.path().join("journal.jsonl"));
        assert_eq!(reconcile(dir.path()).len(), 1);
        let marked = mark(dir.path(), &rec.id, State::Allocating)
            .unwrap()
            .unwrap();
        assert_eq!(marked.state, State::Allocating);
        assert_eq!(marked.created_unix, rec.created_unix);
        assert_eq!(load(dir.path()).len(), 1);
        assert_eq!(load(dir.path())[0].state, State::Allocating);
        transition(dir.path(), &rec.id, State::Running)
            .unwrap()
            .unwrap();
        assert_eq!(load(dir.path())[0].state, State::Running);
        let lines = fs::read_to_string(journal_path(dir.path())).unwrap();
        assert_eq!(lines.lines().count(), 3);
        let mut raw = String::new();
        fs::File::open(journal_path(dir.path()))
            .unwrap()
            .read_to_string(&mut raw)
            .unwrap();
        assert!(raw.contains("running"));
    }

    #[test]
    fn mark_same_state_appends_nothing_and_unknown_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let rec = begin(dir.path(), "run1", "port", "3000").unwrap();
        mark(dir.path(), &rec.id, State::Pending).unwrap().unwrap();
        assert_eq!(
            fs::read_to_string(journal_path(dir.path()))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert!(
            mark(dir.path(), "no-such-id", State::Running)
                .unwrap()
                .is_none()
        );
        assert!(!release(dir.path(), "no-such-id").unwrap());
    }

    #[test]
    fn release_is_idempotent_and_reconcile_excludes_released() {
        let dir = tempfile::tempdir().unwrap();
        let a = begin(dir.path(), "run1", "tmp", "/tmp/a").unwrap();
        let b = begin(dir.path(), "run1", "tmp", "/tmp/b").unwrap();
        mark(dir.path(), &a.id, State::Prepared).unwrap();
        mark(dir.path(), &b.id, State::Running).unwrap();
        assert_eq!(reconcile(dir.path()).len(), 2);
        assert!(release(dir.path(), &a.id).unwrap());
        assert_eq!(load(dir.path()).len(), 2);
        assert_eq!(reconcile(dir.path()).len(), 1);
        assert_eq!(reconcile(dir.path())[0].id, b.id);
        assert!(!release(dir.path(), &a.id).unwrap());
        assert!(!release(dir.path(), &a.id).unwrap());
        assert_eq!(
            load(dir.path())
                .iter()
                .find(|r| r.id == a.id)
                .unwrap()
                .state,
            State::Released
        );
        let lines = fs::read_to_string(journal_path(dir.path())).unwrap();
        assert_eq!(lines.matches("released").count(), 1);
    }

    #[test]
    fn state_names_roundtrip() {
        let states = [
            State::Pending,
            State::Allocating,
            State::Prepared,
            State::Starting,
            State::Running,
            State::Stopping,
            State::RollingBack,
            State::Released,
        ];
        for state in states {
            assert_eq!(State::parse(state.as_str()).unwrap(), state);
        }
        assert!(State::parse("nope").is_err());
    }

    #[test]
    fn reconcile_returns_record_left_in_allocating() {
        let dir = tempfile::tempdir().unwrap();
        let rec = begin(dir.path(), "run1", "port", "3000").unwrap();
        mark(dir.path(), &rec.id, State::Allocating)
            .unwrap()
            .unwrap();
        let found = reconcile(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, rec.id);
        assert_eq!(found[0].state, State::Allocating);
    }

    #[test]
    fn reconcile_excludes_rolling_back_record_after_release() {
        let dir = tempfile::tempdir().unwrap();
        let rec = begin(dir.path(), "run1", "port", "3000").unwrap();
        mark(dir.path(), &rec.id, State::RollingBack)
            .unwrap()
            .unwrap();
        assert_eq!(reconcile(dir.path()).len(), 1);
        assert!(release(dir.path(), &rec.id).unwrap());
        assert!(reconcile(dir.path()).is_empty());
        assert_eq!(load(dir.path())[0].state, State::Released);
    }

    #[test]
    fn reconcile_run_excludes_other_run() {
        let dir = tempfile::tempdir().unwrap();
        let a = begin(dir.path(), "run-a", "port", "3000").unwrap();
        let b = begin(dir.path(), "run-b", "port", "3001").unwrap();
        let found = reconcile_run(dir.path(), "run-a");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, a.id);
        assert_eq!(found[0].run, "run-a");
        assert!(!found.iter().any(|r| r.id == b.id));
    }

    #[test]
    fn set_value_keeps_id_and_state() {
        let dir = tempfile::tempdir().unwrap();
        let rec = begin(dir.path(), "run1", "proc", "").unwrap();
        mark(dir.path(), &rec.id, State::Allocating).unwrap();
        let updated = set_value(dir.path(), &rec.id, "4242").unwrap().unwrap();
        assert_eq!(updated.id, rec.id);
        assert_eq!(updated.state, State::Allocating);
        let open = reconcile_run(dir.path(), "run1");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].value, "4242");
        assert!(set_value(dir.path(), "missing", "1").unwrap().is_none());
    }
}
