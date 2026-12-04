//! Resource ownership registry: every allocation is recorded against a run in h1's own
//! session dir (`resources.json`), so `release`/`gc` can free them and doctor can flag
//! leaks belonging to runs that are no longer live.

use std::{
    collections::HashSet,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Worktree,
    Clone,
    Tmp,
    Port,
    Proc,
}

impl Kind {
    pub fn parse(s: &str) -> Result<Kind, String> {
        match s {
            "worktree" => Ok(Kind::Worktree),
            "clone" => Ok(Kind::Clone),
            "tmp" => Ok(Kind::Tmp),
            "port" => Ok(Kind::Port),
            "proc" => Ok(Kind::Proc),
            other => Err(format!("unknown resource kind: {other}")),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Worktree => "worktree",
            Kind::Clone => "clone",
            Kind::Tmp => "tmp",
            Kind::Port => "port",
            Kind::Proc => "proc",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Resource {
    pub kind: Kind,
    pub value: String,
    pub run: String,
    pub created_unix: u64,
}

pub fn store_path(dir: &Path) -> PathBuf {
    dir.join("resources.json")
}

/// The lock file beside the registry. It is never removed: removing it would let a second
/// process lock a fresh file while the first still holds the old one.
fn lock_path(dir: &Path) -> PathBuf {
    dir.join("resources.lock")
}

/// An OS lock on the registry, held until dropped. The OS frees it when the holder dies, so a
/// killed `h1` never leaves the registry locked.
fn lock(dir: &Path, exclusive: bool) -> io::Result<fs::File> {
    fs::create_dir_all(dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path(dir))?;
    if exclusive {
        file.lock()?;
    } else {
        file.lock_shared()?;
    }
    Ok(file)
}

/// Read the registry with the lock already held. A missing file is an empty registry; an
/// unreadable or malformed one is an error, never silently empty, so no caller can claim a
/// resource another run owns or write an empty file over everyone's records.
fn read(dir: &Path) -> io::Result<Vec<Resource>> {
    let path = store_path(dir);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("read {}: {e}", path.display()),
            ));
        }
    };
    serde_json::from_str(&text).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is malformed ({e}); fix or move it aside",
                path.display()
            ),
        )
    })
}

/// Replace the registry whole, with the lock already held: write a side file, sync it, rename it
/// over. A reader or a crash sees the old snapshot or the new one, never a partial file.
fn write(dir: &Path, items: &[Resource]) -> io::Result<()> {
    let text = serde_json::to_string_pretty(items)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let path = store_path(dir);
    let tmp = dir.join(format!("resources.json.{}.tmp", std::process::id()));
    let result = fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, &path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| io::Error::new(e.kind(), format!("write {}: {e}", path.display())))
}

/// A consistent snapshot of the registry, read under a shared lock.
pub fn load(dir: &Path) -> io::Result<Vec<Resource>> {
    if !store_path(dir).exists() && !lock_path(dir).exists() {
        return Ok(Vec::new());
    }
    let _guard = lock(dir, false)?;
    read(dir)
}

/// One read-check-change-write transaction under the exclusive lock. `change` sees every
/// record and edits them in place; the registry is written back only when it changed.
pub fn transact<T>(
    dir: &Path,
    change: impl FnOnce(&mut Vec<Resource>) -> io::Result<T>,
) -> io::Result<T> {
    let _guard = lock(dir, true)?;
    let mut items = read(dir)?;
    let before = items.clone();
    let out = change(&mut items)?;
    if items != before {
        write(dir, &items)?;
    }
    Ok(out)
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
pub fn alloc(dir: &Path, kind: Kind, value: &str, run: &str) -> io::Result<Resource> {
    transact(dir, |items| Ok(claim(items, kind, value, run)))
}

/// Record `value` for `run` inside a transaction; claiming the same thing twice is one record.
pub fn claim(items: &mut Vec<Resource>, kind: Kind, value: &str, run: &str) -> Resource {
    if let Some(existing) = items
        .iter()
        .find(|r| r.kind == kind && r.value == value && r.run == run)
    {
        return existing.clone();
    }
    let resource = Resource {
        kind,
        value: value.to_string(),
        run: run.to_string(),
        created_unix: now_unix(),
    };
    items.push(resource.clone());
    resource
}

/// Whether a resource kind's value is a filesystem path.
pub fn is_path_kind(kind: Kind) -> bool {
    matches!(kind, Kind::Worktree | Kind::Clone | Kind::Tmp)
}

/// Makes a path value absolute against `cwd`, so a later `release`/`gc` run from another
/// directory frees the same path that was allocated, never a different relative one.
pub fn absolute_value(kind: Kind, value: &str, cwd: &Path) -> String {
    if !is_path_kind(kind) {
        return value.to_string();
    }
    let path = Path::new(value);
    if path.is_absolute() {
        value.to_string()
    } else {
        cwd.join(path).display().to_string()
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `Some(true)` when `dir` is inside a git work tree with uncommitted or untracked changes,
/// `Some(false)` when it is a clean work tree, `None` when it is not a git work tree.
fn git_dirty(dir: &Path) -> Option<bool> {
    git(dir, &["rev-parse", "--is-inside-work-tree"]).filter(|out| out == "true")?;
    git(dir, &["status", "--porcelain"]).map(|out| !out.is_empty())
}

/// Frees one resource. `Err(reason)` means it was deliberately kept: work that is not
/// committed is never deleted, and a git worktree is only removed through git (never
/// `--force`), which keeps its branch and refuses a dirty or locked worktree.
pub fn free_one(r: &Resource) -> Result<(), String> {
    match r.kind {
        Kind::Worktree => {
            let path = Path::new(&r.value);
            if !path.exists() {
                return Ok(());
            }
            match git_dirty(path) {
                None => fs::remove_dir_all(path).map_err(|e| e.to_string()),
                Some(true) => Err("uncommitted changes".to_string()),
                Some(false) => {
                    let common = git(
                        path,
                        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                    )
                    .ok_or("cannot find its repository")?;
                    let output = Command::new("git")
                        .arg("-C")
                        .arg(&common)
                        .args(["worktree", "remove"])
                        .arg(path)
                        .output()
                        .map_err(|e| e.to_string())?;
                    if output.status.success() {
                        let _ = Command::new("git")
                            .arg("-C")
                            .arg(&common)
                            .args(["worktree", "prune"])
                            .output();
                        Ok(())
                    } else {
                        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
                    }
                }
            }
        }
        Kind::Clone | Kind::Tmp => {
            let path = Path::new(&r.value);
            if r.kind == Kind::Clone && git_dirty(path) == Some(true) {
                return Err("uncommitted changes".to_string());
            }
            if path.is_dir() {
                fs::remove_dir_all(path).map_err(|e| e.to_string())
            } else if path.is_file() {
                fs::remove_file(path).map_err(|e| e.to_string())
            } else {
                Ok(())
            }
        }
        Kind::Port => Ok(()),
        Kind::Proc => {
            // `PID`, or `PID@START` from a setup `alloc "proc"`: then a process that merely
            // reuses the id is left alone.
            ::battleplan::hooks::stop_proc(&r.value);
            Ok(())
        }
    }
}

/// What a release did: `freed` are removed from the registry and, unless another run
/// still owns the same value, gone from disk too; `kept` were refused by `free_one`
/// (with its reason) and stay recorded, so `resources` and doctor still show them.
#[derive(Debug, Default)]
pub struct Released {
    pub freed: Vec<Resource>,
    pub kept: Vec<(Resource, String)>,
}

pub fn release(dir: &Path, run: Option<&str>) -> io::Result<Released> {
    release_matching(dir, run, None, None)
}

/// `release`, narrowed to one kind and, optionally, one value: a lifecycle `release` step frees
/// only what its own session claimed. Records outside the filter stay, like other runs' records.
pub fn release_matching(
    dir: &Path,
    run: Option<&str>,
    kind: Option<Kind>,
    value: Option<&str>,
) -> io::Result<Released> {
    // Nothing was ever claimed here: leave the directory untouched (no lock file either).
    if !store_path(dir).exists() {
        return Ok(Released::default());
    }
    let wanted =
        |r: &Resource| kind.is_none_or(|k| k == r.kind) && value.is_none_or(|v| v == r.value);
    transact(dir, |records| {
        let items = std::mem::take(records);
        let mut released = Released::default();
        let mut remainder = Vec::new();
        // Keys still owned by a run this release does not target: freeing one
        // would free the other run's resource too. Keys freed earlier in this
        // call: a second entry for the same value frees nothing more.
        let survivors: Vec<(Kind, String)> = items
            .iter()
            .filter(|r| run.is_some_and(|run| run != r.run))
            .map(|r| (r.kind, r.value.clone()))
            .collect();
        let mut freed_keys: Vec<(Kind, String)> = Vec::new();
        for item in items {
            if run.is_some_and(|run| run != item.run) || !wanted(&item) {
                remainder.push(item);
                continue;
            }
            let key = (item.kind, item.value.clone());
            if survivors.contains(&key) || freed_keys.contains(&key) {
                released.freed.push(item);
                freed_keys.push(key);
                continue;
            }
            match free_one(&item) {
                Ok(()) => {
                    freed_keys.push(key);
                    released.freed.push(item);
                }
                Err(reason) => {
                    remainder.push(item.clone());
                    released.kept.push((item, reason));
                }
            }
        }
        *records = remainder;
        Ok(released)
    })
}

pub fn leaked<'a>(items: &'a [Resource], live: &HashSet<String>) -> Vec<&'a Resource> {
    items.iter().filter(|r| !live.contains(&r.run)).collect()
}

pub fn age_secs(r: &Resource, now: u64) -> u64 {
    now.saturating_sub(r.created_unix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_matching_frees_only_the_named_kind_and_value() {
        let dir = tempfile::tempdir().unwrap();
        alloc(dir.path(), Kind::Port, "46001", "R").unwrap();
        alloc(dir.path(), Kind::Port, "46002", "R").unwrap();
        alloc(dir.path(), Kind::Port, "46003", "S").unwrap();
        let released =
            release_matching(dir.path(), Some("R"), Some(Kind::Port), Some("46002")).unwrap();
        assert_eq!(released.freed.len(), 1);
        assert_eq!(released.freed[0].value, "46002");
        let left: Vec<String> = load(dir.path())
            .unwrap()
            .into_iter()
            .map(|r| r.value)
            .collect();
        assert_eq!(left, ["46001", "46003"]);
        let again =
            release_matching(dir.path(), Some("R"), Some(Kind::Port), Some("46002")).unwrap();
        assert!(
            again.freed.is_empty(),
            "a second release frees nothing more"
        );
    }

    fn res(kind: Kind, value: &str, run: &str) -> Resource {
        Resource {
            kind,
            value: value.to_string(),
            run: run.to_string(),
            created_unix: 100,
        }
    }

    #[test]
    fn alloc_load_roundtrip_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let r = alloc(&store, Kind::Tmp, "/tmp/x", "run1").unwrap();
        assert_eq!(r.kind, Kind::Tmp);
        assert_eq!(r.value, "/tmp/x");
        assert_eq!(r.run, "run1");
        assert!(r.created_unix > 0);
        assert_eq!(load(&store).unwrap(), vec![r]);
        assert_eq!(store_path(&store), store.join("resources.json"));
        // Same kind/value/run dedups; different run is not a duplicate.
        let a = alloc(dir.path(), Kind::Port, "3000", "run1").unwrap();
        let b = alloc(dir.path(), Kind::Port, "3000", "run1").unwrap();
        assert_eq!(a, b);
        assert_eq!(load(dir.path()).unwrap().len(), 1);
        alloc(dir.path(), Kind::Port, "3000", "run2").unwrap();
        assert_eq!(load(dir.path()).unwrap().len(), 2);
    }

    #[test]
    fn release_frees_only_the_selected_run() {
        let store = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let a_dir = data.path().join("a_dir");
        let a_file = data.path().join("a_file");
        let b_dir = data.path().join("b_dir");
        fs::create_dir(&a_dir).unwrap();
        fs::write(&a_file, b"x").unwrap();
        fs::create_dir(&b_dir).unwrap();
        alloc(store.path(), Kind::Tmp, a_dir.to_str().unwrap(), "A").unwrap();
        alloc(store.path(), Kind::Tmp, a_file.to_str().unwrap(), "A").unwrap();
        alloc(store.path(), Kind::Tmp, b_dir.to_str().unwrap(), "B").unwrap();
        let released = release(store.path(), Some("A")).unwrap();
        assert_eq!(released.freed.len(), 2);
        assert!(released.kept.is_empty());
        assert!(!a_dir.exists());
        assert!(!a_file.exists());
        assert!(b_dir.exists());
        let left = load(store.path()).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].run, "B");
        // release(None) frees all runs.
        let dir = tempfile::tempdir().unwrap();
        alloc(dir.path(), Kind::Port, "3000", "A").unwrap();
        alloc(dir.path(), Kind::Port, "3001", "B").unwrap();
        let released = release(dir.path(), None).unwrap();
        assert_eq!(released.freed.len(), 2);
        assert!(load(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn release_second_time_frees_nothing_more() {
        let store = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let a_dir = data.path().join("a_dir");
        let b_dir = data.path().join("b_dir");
        fs::create_dir(&a_dir).unwrap();
        fs::create_dir(&b_dir).unwrap();
        alloc(store.path(), Kind::Tmp, a_dir.to_str().unwrap(), "A").unwrap();
        alloc(store.path(), Kind::Tmp, b_dir.to_str().unwrap(), "B").unwrap();
        let first = release(store.path(), Some("A")).unwrap();
        assert_eq!(first.freed.len(), 1);
        assert!(first.kept.is_empty());
        assert!(!a_dir.exists());
        assert!(b_dir.exists());
        let before = fs::read_to_string(store_path(store.path())).unwrap();
        let second = release(store.path(), Some("A")).unwrap();
        assert!(second.freed.is_empty());
        assert!(second.kept.is_empty());
        assert!(b_dir.exists());
        assert_eq!(load(store.path()).unwrap().len(), 1);
        assert_eq!(load(store.path()).unwrap()[0].run, "B");
        let after = fs::read_to_string(store_path(store.path())).unwrap();
        assert_eq!(before, after);
        fs::create_dir(&a_dir).unwrap();
        alloc(store.path(), Kind::Tmp, a_dir.to_str().unwrap(), "B").unwrap();
        let third = release(store.path(), Some("A")).unwrap();
        assert!(third.freed.is_empty());
        assert!(a_dir.exists());
        assert_eq!(load(store.path()).unwrap().len(), 2);
    }

    #[test]
    fn release_run_a_leaves_run_b_in_file() {
        let store = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let shared = data.path().join("shared");
        let b_only = data.path().join("b_only");
        fs::create_dir(&shared).unwrap();
        fs::create_dir(&b_only).unwrap();
        alloc(store.path(), Kind::Tmp, shared.to_str().unwrap(), "A").unwrap();
        alloc(store.path(), Kind::Tmp, shared.to_str().unwrap(), "B").unwrap();
        alloc(store.path(), Kind::Tmp, b_only.to_str().unwrap(), "B").unwrap();
        alloc(store.path(), Kind::Port, "3000", "A").unwrap();
        alloc(store.path(), Kind::Port, "3000", "B").unwrap();
        let released = release(store.path(), Some("A")).unwrap();
        assert_eq!(released.freed.len(), 2);
        assert!(released.kept.is_empty());
        assert!(shared.exists());
        assert!(b_only.exists());
        let left = load(store.path()).unwrap();
        assert_eq!(left.len(), 3);
        assert!(left.iter().all(|r| r.run == "B"));
        assert!(
            left.iter()
                .any(|r| r.kind == Kind::Tmp && r.value == shared.to_str().unwrap())
        );
        assert!(
            left.iter()
                .any(|r| r.kind == Kind::Tmp && r.value == b_only.to_str().unwrap())
        );
        assert!(
            left.iter()
                .any(|r| r.kind == Kind::Port && r.value == "3000")
        );
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }

    /// A repo with one linked worktree on its own branch, committed past the base.
    fn repo_with_worktree(base: &Path) -> (PathBuf, PathBuf) {
        let repo = base.join("repo");
        fs::create_dir(&repo).unwrap();
        git_ok(&repo, &["init", "-q"]);
        git_ok(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let wt = base.join("wt");
        git_ok(
            &repo,
            &["worktree", "add", "-q", "-b", "work", wt.to_str().unwrap()],
        );
        fs::write(wt.join("done.txt"), "x").unwrap();
        git_ok(&wt, &["add", "done.txt"]);
        git_ok(&wt, &["commit", "-q", "-m", "work"]);
        (repo, wt)
    }

    #[test]
    fn worktree_and_clone_release_keeps_dirty_removes_clean() {
        // Dirty worktree is kept and stays recorded.
        let base = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let (_repo, wt) = repo_with_worktree(base.path());
        fs::write(wt.join("uncommitted.txt"), "keep me").unwrap();
        alloc(store.path(), Kind::Worktree, wt.to_str().unwrap(), "R").unwrap();
        let released = release(store.path(), Some("R")).unwrap();
        assert!(released.freed.is_empty());
        assert_eq!(released.kept.len(), 1);
        assert!(wt.join("uncommitted.txt").exists());
        assert_eq!(load(store.path()).unwrap().len(), 1);
        // Clean worktree is removed through git and its branch kept.
        let base = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let (repo, wt) = repo_with_worktree(base.path());
        alloc(store.path(), Kind::Worktree, wt.to_str().unwrap(), "R").unwrap();
        let released = release(store.path(), Some("R")).unwrap();
        assert_eq!(released.freed.len(), 1, "kept: {:?}", released.kept);
        assert!(!wt.exists());
        // The branch, and so every commit made in the worktree, survives.
        git_ok(&repo, &["rev-parse", "--verify", "-q", "refs/heads/work"]);
        let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(list.matches("worktree ").count(), 1, "{list}");
        assert!(load(store.path()).unwrap().is_empty());
        // Dirty clone is kept.
        let base = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let clone = base.path().join("clone");
        fs::create_dir(&clone).unwrap();
        git_ok(&clone, &["init", "-q"]);
        fs::write(clone.join("new.txt"), "x").unwrap();
        alloc(store.path(), Kind::Clone, clone.to_str().unwrap(), "R").unwrap();
        let released = release(store.path(), Some("R")).unwrap();
        assert_eq!(released.kept.len(), 1);
        assert!(clone.join("new.txt").exists());
    }

    #[test]
    fn leaked_load_and_kind_helpers() {
        // absolute_value joins relative paths only for path kinds.
        let cwd = Path::new("/work");
        assert_eq!(
            absolute_value(Kind::Worktree, "wt/a", cwd),
            cwd.join("wt/a").display().to_string()
        );
        assert_eq!(absolute_value(Kind::Port, "3000", cwd), "3000");
        assert_eq!(absolute_value(Kind::Proc, "42", cwd), "42");
        let abs = std::env::temp_dir().join("x").display().to_string();
        assert_eq!(absolute_value(Kind::Tmp, &abs, cwd), abs);
        // leaked() returns only dead runs.
        let items = vec![
            res(Kind::Tmp, "/a", "live1"),
            res(Kind::Tmp, "/b", "dead1"),
            res(Kind::Tmp, "/c", "dead2"),
        ];
        let live: HashSet<String> = ["live1".to_string()].into_iter().collect();
        let out = leaked(&items, &live);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].value, "/b");
        assert_eq!(out[1].value, "/c");
        // A missing store is empty; a corrupt one is an error, never empty.
        let dir = tempfile::tempdir().unwrap();
        fs::write(store_path(dir.path()), "not json {{").unwrap();
        assert!(
            load(dir.path()).is_err(),
            "a malformed registry must not read as empty"
        );
        assert!(alloc(dir.path(), Kind::Port, "1", "r").is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(load(empty.path()).unwrap().is_empty());
        // Kind parsing and age.
        assert_eq!(Kind::parse("worktree").unwrap(), Kind::Worktree);
        assert_eq!(Kind::parse("proc").unwrap().as_str(), "proc");
        assert!(Kind::parse("bogus").is_err());
        let r = res(Kind::Tmp, "/a", "run1");
        assert_eq!(age_secs(&r, 150), 50);
        assert_eq!(age_secs(&r, 50), 0);
    }
}
