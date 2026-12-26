//! The version store: snapshots of a scope in a private git repository,
//! with alternatives that fork from any version and go their own way.
//! The scope's own repository is never touched: git runs with its own
//! GIT_DIR, index and config, and no hooks.

use std::fs;
use std::io::Write;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub unit: String,
    pub attempt: u32,
}

impl Who {
    pub fn new(unit: &str, attempt: u32) -> Who {
        Who {
            unit: unit.to_owned(),
            attempt,
        }
    }
    /// Changes no unit can claim, such as shell edits: recorded as shared.
    pub fn shared() -> Who {
        Who::new("shared", 0)
    }
    fn key(&self) -> String {
        format!("{}-{}", clean(&self.unit), self.attempt)
    }
}

pub enum Paths {
    All,
    Only(Vec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VersionId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlobId(pub String);

impl std::fmt::Display for VersionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", &self.0[..self.0.len().min(12)])
    }
}

#[derive(Debug, Clone)]
pub struct Version {
    pub id: VersionId,
    pub parent: Option<VersionId>,
    pub who: Who,
    pub why: String,
    pub time: i64,
}

#[derive(Debug, Clone)]
pub struct Fork {
    pub dir: PathBuf,
    pub origin: VersionId,
    pub latest: VersionId,
}

/// A snapshot the writer took: a new version, or an action whose state
/// an existing version already holds.
#[derive(Debug, Clone)]
pub struct Made {
    pub who: Who,
    pub id: VersionId,
    /// False when nothing changed and `id` is the version already
    /// holding this state.
    pub new: bool,
    /// The action and, for a new version, the files it changed.
    pub why: String,
    /// What changed since the parent, capped and masked. None for a
    /// chain's first version, which is the whole tree.
    pub diff: Option<String>,
}

/// `why`, then the first few names, on one line that fits. A name
/// with a space, comma or quote is quoted, so recap can read the
/// exact names back instead of guessing where one ends.
fn describe(why: &str, files: &[String]) -> String {
    if files.is_empty() {
        return why.to_owned();
    }
    let mut why = why.to_owned();
    let mut shown: Vec<String> = Vec::new();
    for file in files.iter().take(3) {
        let plain = !file.is_empty()
            && !file
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | '"' | '\\'));
        let name = if plain {
            file.clone()
        } else {
            format!("{file:?}")
        };
        let more = files.len() - shown.len() - 1;
        let tail = if more > 0 {
            format!(" +{more} more").chars().count()
        } else {
            0
        };
        let joined: usize = shown.iter().map(|s| s.chars().count() + 2).sum();
        let len = why.chars().count() + 2 + joined + name.chars().count() + tail;
        if len > 110 {
            if shown.is_empty() {
                let room = 110usize.saturating_sub(2 + name.chars().count() + tail);
                if room >= 10 {
                    why = why.chars().take(room).collect();
                    shown.push(name);
                }
            }
            break;
        }
        shown.push(name);
    }
    let more = files.len() - shown.len();
    let tail = if more > 0 {
        format!(" +{more} more")
    } else {
        String::new()
    };
    if shown.is_empty() {
        let room = 110usize.saturating_sub(1 + tail.chars().count());
        let head: String = why.chars().take(room).collect();
        return format!("{head}:{tail}");
    }
    format!("{why}: {}{tail}", shown.join(", "))
}

/// The only interface the rest of H1 talks to, so the engine can be swapped.
pub trait Versions: Send + Sync {
    fn snapshot(&self, who: &Who, paths: Paths, why: &str) -> Result<VersionId, String>;
    fn log(&self, filter: &Who) -> Result<Vec<Version>, String>;
    fn diff(&self, from: &VersionId, to: &VersionId) -> Result<String, String>;
    fn restore(&self, id: &VersionId, paths: &[PathBuf]) -> Result<(), String>;
    fn put(&self, text: &[u8]) -> Result<BlobId, String>;
    fn get(&self, blob: &BlobId, at: Range<u64>) -> Result<Vec<u8>, String>;
}

pub struct GitVersions {
    scope: PathBuf,
    state: PathBuf,
    secrets: Vec<String>,
    skipped: Mutex<Vec<PathBuf>>,
    lock: Mutex<()>,
}

fn clean(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        "unit".into()
    } else {
        out
    }
}

/// Env files and H1's or git's own folders are never put in a version.
fn env_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    name.starts_with(".env")
        || name.ends_with(".env")
        || path
            .components()
            .any(|c| c.as_os_str() == ".h1" || c.as_os_str() == ".git")
}

fn io<T>(r: std::io::Result<T>) -> Result<T, String> {
    r.map_err(|e| e.to_string())
}

/// Mask known secret values out of text, for transcripts and briefs.
pub fn mask(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets.iter().filter(|s| s.len() >= 6) {
        out = out.replace(secret.as_str(), "<secret>");
    }
    out
}

impl GitVersions {
    pub fn new(scope: &Path, state: &Path, secrets: Vec<String>) -> Result<GitVersions, String> {
        let scope = fs::canonicalize(scope).unwrap_or_else(|_| scope.to_path_buf());
        let store = GitVersions {
            scope,
            state: state.to_path_buf(),
            secrets: secrets.into_iter().filter(|s| s.len() >= 6).collect(),
            skipped: Mutex::new(Vec::new()),
            lock: Mutex::new(()),
        };
        store.init()?;
        Ok(store)
    }

    /// The store for a scope: a fork folder points back at its origin store.
    pub fn open_for(scope: &Path, secrets: Vec<String>) -> Result<GitVersions, String> {
        let scope = fs::canonicalize(scope).unwrap_or_else(|_| scope.to_path_buf());
        let store = store_of(&scope);
        let state = store.parent().ok_or("no state folder")?;
        GitVersions::new(&scope, state, secrets)
    }

    pub fn scope(&self) -> &Path {
        &self.scope
    }

    /// Files the last snapshot left out because they held a known secret.
    pub fn skipped(&self) -> Vec<PathBuf> {
        self.skipped.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn git_dir(&self) -> PathBuf {
        self.state.join("versions.git")
    }

    /// Hold the store against other processes while writing to it. A git lock
    /// file in one of `clear` is then one a killed process left behind, which
    /// would fail every later snapshot, so it goes.
    fn hold(&self, clear: &[PathBuf]) -> Result<fs::File, String> {
        let held = io(fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.state.join("versions.lock")))?;
        io(held.lock())?;
        for path in clear {
            let _ = fs::remove_file(path);
        }
        Ok(held)
    }

    /// The lock files git would leave beside the refs of `prefix`.
    fn ref_locks(&self, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(self.git_dir().join(prefix))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "lock"))
            .collect()
    }

    fn init(&self) -> Result<(), String> {
        io(fs::create_dir_all(self.state.join("index")))?;
        let dir = self.git_dir();
        if !dir.join("HEAD").exists() {
            io(fs::create_dir_all(&self.state))?;
            let out = Command::new("git")
                .args(["init", "--bare", "-q"])
                .arg(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output();
            let out = io(out)?;
            if !out.status.success() {
                return Err(format!(
                    "git init: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        // Exact bytes: the project's .gitattributes must not rewrite files.
        let info = dir.join("info");
        io(fs::create_dir_all(&info))?;
        io(fs::write(
            info.join("attributes"),
            "* -text -eol -ident -filter -working-tree-encoding\n",
        ))?;
        Ok(())
    }

    fn run(
        &self,
        args: &[&str],
        index: Option<&Path>,
        stdin: Option<&[u8]>,
    ) -> Result<(i32, Vec<u8>), String> {
        let index = index
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.state.join("index/default"));
        let mut cmd = Command::new("git");
        cmd.args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .current_dir(&self.scope)
        .env("GIT_DIR", self.git_dir())
        .env("GIT_WORK_TREE", &self.scope)
        .env("GIT_INDEX_FILE", &index)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "h1")
        .env("GIT_AUTHOR_EMAIL", "h1@localhost")
        .env("GIT_COMMITTER_NAME", "h1")
        .env("GIT_COMMITTER_EMAIL", "h1@localhost")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = io(cmd.spawn())?;
        if let Some(bytes) = stdin {
            io(child.stdin.take().unwrap().write_all(bytes))?;
        }
        let out = io(child.wait_with_output())?;
        let code = out.status.code().unwrap_or(1);
        if code != 0 && args.first() != Some(&"check-ignore") {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(format!(
                "git {}: {err}",
                args.first().copied().unwrap_or("")
            ));
        }
        Ok((code, out.stdout))
    }

    fn git(
        &self,
        args: &[&str],
        index: Option<&Path>,
        stdin: Option<&[u8]>,
    ) -> Result<Vec<u8>, String> {
        Ok(self.run(args, index, stdin)?.1)
    }

    fn git_text(&self, args: &[&str], index: Option<&Path>) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.git(args, index, None)?)
            .trim()
            .to_owned())
    }

    fn resolve(&self, id: &VersionId) -> Result<VersionId, String> {
        let spec = format!("{}^ {{commit}}", id.0).replace(' ', "");
        let full = self
            .git_text(&["rev-parse", "--verify", "-q", &spec], None)
            .map_err(|_| format!("no such version: {}", id.0))?;
        Ok(VersionId(full))
    }
    pub fn forks(&self) -> Vec<Fork> {
        let text = fs::read_to_string(self.state.join("forks.tsv")).unwrap_or_default();
        text.lines()
            .filter_map(|line| {
                let mut parts = line.split(char::from(9));
                Some(Fork {
                    dir: PathBuf::from(parts.next()?),
                    origin: VersionId(parts.next()?.to_owned()),
                    latest: VersionId(parts.next()?.to_owned()),
                })
            })
            .collect()
    }

    fn save_forks(&self, forks: &[Fork]) -> Result<(), String> {
        io(fs::create_dir_all(&self.state))?;
        let mut text = String::new();
        for fork in forks {
            text.push_str(&format!(
                "{}\t{}\t{}\n",
                fork.dir.display(),
                fork.origin.0,
                fork.latest.0
            ));
        }
        io(fs::write(self.state.join("forks.tsv"), text))
    }

    fn fork_entry(&self) -> Option<Fork> {
        self.forks().into_iter().find(|f| f.dir == self.scope)
    }
    fn ref_prefix(&self, who: &Who) -> String {
        if self.fork_entry().is_some() {
            let hash = crate::scope::fnv(self.scope.as_os_str().as_encoded_bytes());
            format!(
                "refs/h1/fork-{hash:016x}/{}/{}",
                clean(&who.unit),
                who.attempt
            )
        } else {
            format!("refs/h1/{}/{}", clean(&who.unit), who.attempt)
        }
    }

    fn refs(&self, prefix: &str) -> Vec<(u64, VersionId)> {
        let Ok(text) = self.git_text(
            &["for-each-ref", "--format=%(refname) %(objectname)", prefix],
            None,
        ) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|line| {
                let (name, id) = line.rsplit_once(' ')?;
                let seq: u64 = name.rsplit('/').next()?.parse().ok()?;
                Some((seq, VersionId(id.to_owned())))
            })
            .collect()
    }

    fn latest(&self, who: &Who) -> Option<VersionId> {
        self.refs(&self.ref_prefix(who))
            .into_iter()
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, id)| id)
    }

    fn relative(&self, path: &Path) -> Result<PathBuf, String> {
        let path = if path.is_absolute() {
            path.strip_prefix(&self.scope)
                .map_err(|_| format!("{} is outside the scope", path.display()))?
                .to_path_buf()
        } else {
            path.to_path_buf()
        };
        let mut out = PathBuf::new();
        for part in path.components() {
            match part {
                Component::Normal(name) => out.push(name),
                Component::CurDir => {}
                _ => return Err(format!("{} is outside the scope", path.display())),
            }
        }
        if out.as_os_str().is_empty() {
            return Err("empty path".into());
        }
        Ok(out)
    }
    /// True for a file no snapshot holds, so that a version lacking it says
    /// nothing about whether it existed.
    fn never_versioned(&self, rel: &Path) -> Result<bool, String> {
        let embedded = rel
            .ancestors()
            .skip(1)
            .any(|d| !d.as_os_str().is_empty() && self.scope.join(d).join(".git").exists());
        if env_file(rel) || embedded {
            return Ok(true);
        }
        let mut stdin = rel.as_os_str().as_encoded_bytes().to_vec();
        stdin.push(0);
        let args = ["check-ignore", "-z", "--no-index", "--stdin"];
        // 1 is "not ignored"; anything else, a failure too, keeps the file.
        if self.run(&args, None, Some(&stdin))?.0 != 1 {
            return Ok(true);
        }
        Ok(fs::read(self.scope.join(rel))
            .is_ok_and(|b| self.secrets.iter().any(|s| contains(&b, s.as_bytes()))))
    }

    /// Refuse to write over an ignored file that differs: it is left out of
    /// new versions, so what it holds now could not be brought back.
    fn check_overwrite(&self, entries: &[(String, String, PathBuf)]) -> Result<(), String> {
        let mut stdin = Vec::new();
        for (_, _, rel) in entries {
            if fs::symlink_metadata(self.scope.join(rel)).is_ok() {
                stdin.extend_from_slice(rel.as_os_str().as_encoded_bytes());
                stdin.push(0);
            }
        }
        if stdin.is_empty() {
            return Ok(());
        }
        let args = ["check-ignore", "-z", "--no-index", "--stdin"];
        let (code, ignored) = self.run(&args, None, Some(&stdin))?;
        if code > 1 {
            return Err("cannot tell which files are ignored".into());
        }
        for name in ignored.split(|b| *b == 0).filter(|p| !p.is_empty()) {
            let name = PathBuf::from(String::from_utf8_lossy(name).into_owned());
            let Some((_, oid, _)) = entries.iter().find(|(_, _, rel)| *rel == name) else {
                continue;
            };
            let dest = self.scope.join(&name);
            let now = match fs::read_link(&dest) {
                Ok(to) => Some(to.into_os_string().into_encoded_bytes()),
                Err(_) => fs::read(&dest).ok(),
            };
            if now != Some(self.git(&["cat-file", "blob", oid], None, None)?) {
                return Err(format!(
                    "{} is ignored and changed; move it aside before restoring over it",
                    name.display()
                ));
            }
        }
        Ok(())
    }

    /// Take ignored files, env files and secret-bearing files back out of
    /// the index. Secret-bearing files are named in the return value.
    fn prune(&self, index: &Path) -> Result<Vec<PathBuf>, String> {
        let listed = self.git(&["ls-files", "--cached", "-z"], Some(index), None)?;
        let paths: Vec<PathBuf> = listed
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(String::from_utf8_lossy(p).into_owned()))
            .collect();
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut stdin = Vec::new();
        for path in &paths {
            stdin.extend_from_slice(path.as_os_str().as_encoded_bytes());
            stdin.push(0);
        }
        let (_, ignored_out) = self.run(
            &["check-ignore", "-z", "--no-index", "--stdin"],
            Some(index),
            Some(&stdin),
        )?;
        let ignored: Vec<PathBuf> = ignored_out
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(String::from_utf8_lossy(p).into_owned()))
            .collect();
        let mut remove: Vec<String> = Vec::new();
        let mut skipped = Vec::new();
        for path in &paths {
            if env_file(path) || ignored.contains(path) {
                remove.push(path.to_string_lossy().into_owned());
                continue;
            }
            if !self.secrets.is_empty() {
                let full = self.scope.join(path);
                let is_file = fs::symlink_metadata(&full)
                    .map(|m| m.file_type().is_file())
                    .unwrap_or(false);
                if is_file
                    && let Ok(bytes) = fs::read(&full)
                    && self.secrets.iter().any(|s| contains(&bytes, s.as_bytes()))
                {
                    remove.push(path.to_string_lossy().into_owned());
                    skipped.push(path.clone());
                }
            }
        }
        if !remove.is_empty() {
            let mut args: Vec<&str> = vec!["rm", "--cached", "-q", "--ignore-unmatch", "--"];
            args.extend(remove.iter().map(String::as_str));
            self.git(&args, Some(index), None)?;
        }
        Ok(skipped)
    }
    /// A version's files as (mode, blob, path): all, or only `paths`.
    fn tree_entries(
        &self,
        id: &VersionId,
        paths: Option<&[PathBuf]>,
    ) -> Result<Vec<(String, String, PathBuf)>, String> {
        let mut args: Vec<String> = vec!["ls-tree".into(), "-r".into(), "-z".into(), id.0.clone()];
        if let Some(paths) = paths {
            args.push("--".into());
            args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let listed = self.git(&refs, None, None)?;
        let mut entries = Vec::new();
        for entry in listed.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let text = String::from_utf8_lossy(entry).into_owned();
            let Some((meta, name)) = text.split_once(char::from(9)) else {
                continue;
            };
            let mut fields = meta.split(' ');
            let mode = fields.next().unwrap_or("");
            let _kind = fields.next();
            let Some(oid) = fields.next() else { continue };
            if mode == "160000" {
                continue; // a submodule: its own repository, not ours to copy
            }
            let rel = self.relative(Path::new(name))?;
            entries.push((mode.to_owned(), oid.to_owned(), rel));
        }
        Ok(entries)
    }

    /// Write a version's files under `root`: all of them, or only `paths`.
    /// Every path is checked before the first write, so a refusal (a
    /// link in the way, a folder where a file belongs) changes nothing
    /// instead of stopping halfway through the tree.
    fn write_out(
        &self,
        id: &VersionId,
        root: &Path,
        paths: Option<&[PathBuf]>,
    ) -> Result<usize, String> {
        let entries = self.tree_entries(id, paths)?;
        for (_, _, rel) in &entries {
            check_write(root, rel, &[])?;
        }
        let mut written = 0;
        for (mode, oid, rel) in &entries {
            let dest = root.join(rel);
            if let Some(parent) = dest.parent() {
                io(fs::create_dir_all(parent))?;
            }
            let bytes = self.git(&["cat-file", "blob", oid], None, None)?;
            let _ = fs::remove_file(&dest);
            if mode == "120000" {
                #[cfg(unix)]
                io(std::os::unix::fs::symlink(
                    String::from_utf8_lossy(&bytes).into_owned(),
                    &dest,
                ))?;
                #[cfg(not(unix))]
                io(fs::write(&dest, &bytes))?;
            } else {
                io(fs::write(&dest, &bytes))?;
                #[cfg(unix)]
                if mode == "100755" {
                    use std::os::unix::fs::PermissionsExt;
                    io(fs::set_permissions(
                        &dest,
                        fs::Permissions::from_mode(0o755),
                    ))?;
                }
            }
            written += 1;
        }
        Ok(written)
    }

    /// Fork a version into a new empty folder: an alternative that goes its
    /// own way. Later snapshots there descend from this version.
    pub fn fork(&self, id: &VersionId, dir: &Path) -> Result<Fork, String> {
        refuse_unit()?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "version store lock poisoned".to_string())?;
        let id = self.resolve(id)?;
        let dir = if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            io(std::env::current_dir())?.join(dir)
        };
        if dir.to_string_lossy().contains(char::from(9)) {
            return Err("fork folder name holds a tab".into());
        }
        if dir.exists() {
            let mut entries = io(fs::read_dir(&dir))?;
            if entries.next().is_some() {
                return Err(format!("{} is not empty", dir.display()));
            }
        }
        io(fs::create_dir_all(&dir))?;
        let dir = fs::canonicalize(&dir).unwrap_or(dir);
        self.write_out(&id, &dir, None)?;
        io(fs::create_dir_all(dir.join(".h1")))?;
        io(fs::write(
            dir.join(".h1/versions-state"),
            format!("{}\n", self.state.display()),
        ))?;
        let fork = Fork {
            dir: dir.clone(),
            origin: id.clone(),
            latest: id,
        };
        let mut forks = self.forks();
        forks.retain(|f| f.dir != dir);
        forks.push(fork.clone());
        self.save_forks(&forks)?;
        Ok(fork)
    }

    /// Refuse a bad id or path before anything is written.
    pub fn check(&self, id: &VersionId, paths: &[PathBuf]) -> Result<(), String> {
        self.resolve(id)?;
        paths.iter().try_for_each(|p| self.relative(p).map(|_| ()))
    }

    /// Files `later` has that `earlier` did not: what restoring `earlier`
    /// over `later` leaves where they are.
    pub fn added(&self, earlier: &VersionId, later: &VersionId) -> Result<Vec<String>, String> {
        let (earlier, later) = (self.resolve(earlier)?, self.resolve(later)?);
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            "--name-only",
            "--diff-filter=A",
            &earlier.0,
            &later.0,
        ];
        let out = self.git(&args, None, None)?;
        Ok(out
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect())
    }

    /// Restore a version exactly: remove the files `before` has that it
    /// does not, then bring everything it holds back. Only files held by
    /// `before` are removed, so restoring `before` brings them back.
    /// Returns the removed paths, relative to the scope.
    pub fn restore_exact(&self, id: &VersionId, before: &VersionId) -> Result<Vec<String>, String> {
        refuse_unit()?;
        let id = self.resolve(id)?;
        let added = self.added(&id, before)?;
        // Check every removal and write before changing anything: a
        // refusal halfway would leave the scope neither version.
        let clearing: Vec<PathBuf> = added.iter().map(PathBuf::from).collect();
        for path in &clearing {
            check_remove(&self.scope, path)?;
        }
        let entries = self.tree_entries(&id, None)?;
        for (_, _, rel) in &entries {
            check_write(&self.scope, rel, &clearing)?;
        }
        self.check_overwrite(&entries)?;
        // Remove first: a file in `before` may sit where `id` holds a
        // folder, or the other way round, and writing first would stop
        // on that clash. Folders left empty by a removal go too, so a
        // file can take their place; a folder holding anything else
        // (an untracked file, say) stays, and the write then refuses.
        for path in &added {
            // Remove directly, not via `restore`: when `id` holds a
            // folder at this path, `restore` would try to write the
            // folder's files over the file still sitting there.
            refuse_link(&self.scope, Path::new(path))?;
            let dest = self.scope.join(path);
            if dest.is_dir() && !dest.is_symlink() {
                return Err(format!("{} is a folder here", dest.display()));
            }
            let _ = fs::remove_file(&dest);
        }
        let mut folders: Vec<PathBuf> = added
            .iter()
            .flat_map(|path| {
                Path::new(path)
                    .ancestors()
                    .skip(1)
                    .filter(|a| !a.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .collect::<Vec<_>>()
            })
            .collect();
        folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        folders.dedup();
        for folder in folders {
            let _ = fs::remove_dir(self.scope.join(folder));
        }
        self.restore(&id, &[])?;
        Ok(added)
    }

    /// Keep a finished unit's transcript under a ref, secrets masked.
    pub fn transcript(&self, who: &Who, text: &str) -> Result<BlobId, String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "version store lock poisoned".to_string())?;
        let mut stale = self.ref_locks(&format!("refs/h1-transcripts/{}", clean(&who.unit)));
        let index = self.state.join(format!("index/transcript-{}", who.key()));
        stale.push(index.with_extension("lock"));
        let _held = self.hold(&stale)?;
        let blob = self.put(mask(text, &self.secrets).as_bytes())?;
        let _ = fs::remove_file(&index);
        let cache = format!("100644,{},transcript.txt", blob.0);
        self.git(
            &["update-index", "--add", "--cacheinfo", &cache],
            Some(&index),
            None,
        )?;
        let tree = self.git_text(&["write-tree"], Some(&index))?;
        let message = format!(
            "transcript {}/{}\n\nH1-Who: {}/{}\nH1-Why: transcript",
            who.unit, who.attempt, who.unit, who.attempt
        );
        let commit = self.git_text(&["commit-tree", &tree, "-m", &message], Some(&index))?;
        let name = format!("refs/h1-transcripts/{}/{}", clean(&who.unit), who.attempt);
        self.git(&["update-ref", &name, &commit], None, None)?;
        Ok(blob)
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// A snapshot's id, and what to say about it if it is new.
struct Taken {
    id: VersionId,
    new: Option<(String, Option<VersionId>)>,
}

impl GitVersions {
    fn take(&self, who: &Who, paths: Paths, why: &str) -> Result<Taken, String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "version store lock poisoned".to_string())?;
        let hash = crate::scope::fnv(self.scope.as_os_str().as_encoded_bytes());
        let index = self.state.join(format!("index/{}-{hash:016x}", who.key()));
        let mut stale = self.ref_locks(&self.ref_prefix(who));
        stale.push(index.with_extension("lock"));
        let _held = self.hold(&stale)?;
        match &paths {
            Paths::All => {
                self.git(&["add", "-A", "--", "."], Some(&index), None)?;
            }
            Paths::Only(list) => {
                if list.is_empty() {
                    return self
                        .fork_entry()
                        .map(|f| f.latest)
                        .or_else(|| self.latest(who))
                        .map(|id| Taken { id, new: None })
                        .ok_or_else(|| "nothing to snapshot".to_string());
                }
                for path in list {
                    let rel = self.relative(path)?;
                    let name = rel.to_string_lossy().into_owned();
                    let tracked = self
                        .git_text(&["ls-files", "--", &name], Some(&index))
                        .unwrap_or_default();
                    if self.scope.join(&rel).exists() || !tracked.is_empty() {
                        self.git(&["add", "-A", "--", &name], Some(&index), None)?;
                    }
                }
            }
        }
        let skipped = self.prune(&index)?;
        if let Ok(mut held) = self.skipped.lock() {
            *held = skipped;
        }
        let tree = self.git_text(&["write-tree"], Some(&index))?;
        let parent = self
            .fork_entry()
            .map(|f| f.latest)
            .or_else(|| self.latest(who));
        if let Some(parent) = &parent {
            let spec = format!("{}^ {{tree}}", parent.0).replace(' ', "");
            if self
                .git_text(&["rev-parse", &spec], None)
                .unwrap_or_default()
                == tree
            {
                let id = parent.clone(); // nothing changed: no commit
                return Ok(Taken { id, new: None });
            }
        }
        let said: String = why
            .lines()
            .next()
            .unwrap_or("snapshot")
            .chars()
            .take(120)
            .collect();
        let why_line = match &parent {
            Some(parent) => {
                let args = [
                    "diff-tree",
                    "-r",
                    "-z",
                    "--name-only",
                    "--no-commit-id",
                    &parent.0,
                    &tree,
                ];
                let out = self.git(&args, None, None)?;
                let files: Vec<String> = out
                    .split(|b| *b == 0)
                    .filter(|p| !p.is_empty())
                    .map(|p| String::from_utf8_lossy(p).into_owned())
                    .collect();
                mask(&describe(&said, &files), &self.secrets)
            }
            None => said,
        };
        let message = format!(
            "{why_line}\n\nH1-Who: {}/{}\nH1-Why: {why_line}",
            who.unit, who.attempt
        );
        let mut args: Vec<String> = vec!["commit-tree".into(), tree];
        if let Some(parent) = &parent {
            args.push("-p".into());
            args.push(parent.0.clone());
        }
        args.push("-m".into());
        args.push(message);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let id = VersionId(self.git_text(&refs, Some(&index))?);
        let seq = self
            .refs(&self.ref_prefix(who))
            .into_iter()
            .map(|(seq, _)| seq)
            .max()
            .unwrap_or(0)
            + 1;
        let name = format!("{}/{seq}", self.ref_prefix(who));
        self.git(&["update-ref", &name, &id.0], None, None)?;
        if self.fork_entry().is_some() {
            let mut forks = self.forks();
            for fork in &mut forks {
                if fork.dir == self.scope {
                    fork.latest = id.clone();
                }
            }
            self.save_forks(&forks)?;
        }
        Ok(Taken {
            id,
            new: Some((why_line, parent)),
        })
    }
}

impl Versions for GitVersions {
    fn snapshot(&self, who: &Who, paths: Paths, why: &str) -> Result<VersionId, String> {
        Ok(self.take(who, paths, why)?.id)
    }
    fn log(&self, filter: &Who) -> Result<Vec<Version>, String> {
        let tips = self.git_text(&["for-each-ref", "--format=%(objectname)", "refs/h1"], None)?;
        let tips: Vec<&str> = tips.lines().filter(|l| !l.is_empty()).collect();
        if tips.is_empty() {
            return Ok(Vec::new());
        }
        let sep = char::from(31).to_string();
        let fmt = format!("--format=%H{sep}%P{sep}%ct{sep}%B{sep}");
        // A parent is never listed before its child, even within one second.
        let mut args: Vec<&str> = vec!["log", "--date-order", &fmt];
        args.extend(tips);
        let out = self.git(&args, None, None)?;
        let text = String::from_utf8_lossy(&out).into_owned();
        let mut versions = Vec::new();
        let chunks: Vec<&str> = text.split(char::from(31)).collect();
        for group in chunks.chunks(4) {
            if group.len() < 4 {
                continue;
            }
            let (id, parents, time, body) = (group[0].trim(), group[1], group[2], group[3]);
            if id.is_empty() {
                continue;
            }
            let mut who = Who::shared();
            let mut why = body.lines().next().unwrap_or_default().to_owned();
            for line in body.lines() {
                if let Some(rest) = line.strip_prefix("H1-Who: ")
                    && let Some((unit, attempt)) = rest.rsplit_once('/')
                {
                    who = Who::new(unit, attempt.trim().parse().unwrap_or(0));
                }
                if let Some(rest) = line.strip_prefix("H1-Why: ") {
                    why = rest.to_owned();
                }
            }
            if !filter.unit.is_empty() && clean(&filter.unit) != clean(&who.unit) {
                continue;
            }
            if filter.attempt != 0 && filter.attempt != who.attempt {
                continue;
            }
            versions.push(Version {
                id: VersionId(id.to_owned()),
                parent: parents
                    .split_whitespace()
                    .next()
                    .map(|p| VersionId(p.to_owned())),
                who,
                why,
                time: time.trim().parse().unwrap_or(0),
            });
        }
        versions.sort_by_key(|v| std::cmp::Reverse(v.time));
        Ok(versions)
    }
    fn diff(&self, from: &VersionId, to: &VersionId) -> Result<String, String> {
        let from = self.resolve(from)?;
        let to = self.resolve(to)?;
        let out = self.git(
            &[
                "diff",
                "--no-ext-diff",
                "--binary",
                &from.0,
                &to.0,
                "--",
                ".",
            ],
            None,
            None,
        )?;
        Ok(mask(&String::from_utf8_lossy(&out), &self.secrets))
    }

    fn restore(&self, id: &VersionId, paths: &[PathBuf]) -> Result<(), String> {
        refuse_unit()?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "version store lock poisoned".to_string())?;
        let id = self.resolve(id)?;
        if paths.is_empty() {
            self.check_overwrite(&self.tree_entries(&id, None)?)?;
            self.write_out(&id, &self.scope.clone(), None)?;
            return Ok(());
        }
        // Check every path before changing any of them, so a refusal
        // on a later path leaves the earlier ones as they were.
        for path in paths {
            let rel = self.relative(path)?;
            let entries = self.tree_entries(&id, Some(std::slice::from_ref(&rel)))?;
            if entries.is_empty() {
                check_remove(&self.scope, &rel)?;
                if self.scope.join(&rel).exists() && self.never_versioned(&rel)? {
                    return Err(format!(
                        "{} is never versioned; restore will not remove it",
                        rel.display()
                    ));
                }
            }
            for (_, _, entry) in &entries {
                check_write(&self.scope, entry, &[])?;
            }
            self.check_overwrite(&entries)?;
        }
        for path in paths {
            let rel = self.relative(path)?;
            let written =
                self.write_out(&id, &self.scope.clone(), Some(std::slice::from_ref(&rel)))?;
            if written == 0 {
                // It did not exist in that version: restoring removes it.
                refuse_link(&self.scope, &rel)?;
                let dest = self.scope.join(&rel);
                if dest.is_dir() && !dest.is_symlink() {
                    return Err(format!("{} is a folder here", dest.display()));
                }
                let _ = fs::remove_file(&dest);
            }
        }
        Ok(())
    }
    fn put(&self, text: &[u8]) -> Result<BlobId, String> {
        let out = self.git(&["hash-object", "-w", "--stdin"], None, Some(text))?;
        Ok(BlobId(String::from_utf8_lossy(&out).trim().to_owned()))
    }

    fn get(&self, blob: &BlobId, at: Range<u64>) -> Result<Vec<u8>, String> {
        let spec = format!("{}^ {{blob}}", blob.0).replace(' ', "");
        let full = self
            .git_text(&["rev-parse", "--verify", "-q", &spec], None)
            .map_err(|_| format!("no such blob: {}", blob.0))?;
        let bytes = self.git(&["cat-file", "blob", &full], None, None)?;
        let start = (at.start as usize).min(bytes.len());
        let end = (at.end as usize).min(bytes.len()).max(start);
        Ok(bytes[start..end].to_vec())
    }
}

/// Where a scope's version store is: a fork folder points at its origin's.
pub fn store_of(scope: &Path) -> PathBuf {
    let scope = fs::canonicalize(scope).unwrap_or_else(|_| scope.to_path_buf());
    let state = match fs::read_to_string(scope.join(".h1/versions-state")) {
        Ok(text) if !text.trim().is_empty() => PathBuf::from(text.trim()),
        _ => crate::scope::state_dir(&scope),
    };
    state.join("versions.git")
}

/// Check every object and ref of a store. Reads only.
pub fn verify(store: &Path) -> Result<(), String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(store)
        .args(["fsck", "--full", "--no-dangling", "--no-progress"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = [out.stderr, out.stdout].concat();
    let said = String::from_utf8_lossy(&said);
    let first: Vec<&str> = said.lines().filter(|l| !l.is_empty()).take(2).collect();
    Err(first.join("; "))
}

/// Refuse a path whose folders lead through a link: writing or removing
/// there would change files somewhere else. No version holds a file under
/// a link, so nothing a restore should bring back needs one.
fn refuse_link(root: &Path, rel: &Path) -> Result<(), String> {
    let mut at = root.to_path_buf();
    for part in rel.parent().into_iter().flat_map(Path::components) {
        at.push(part);
        if at.is_symlink() {
            return Err(format!(
                "{} is a link: remove it first, or files behind it would change",
                at.display()
            ));
        }
    }
    Ok(())
}

/// Refuse removing `rel` through a link, or where a folder sits.
fn check_remove(root: &Path, rel: &Path) -> Result<(), String> {
    refuse_link(root, rel)?;
    let dest = root.join(rel);
    if dest.is_dir() && !dest.is_symlink() {
        return Err(format!("{} is a folder here", dest.display()));
    }
    Ok(())
}

/// Whether removing every path in `clearing` leaves the folder at
/// `rel` empty, so the folder itself can go and a file take its place.
fn folder_clears(root: &Path, rel: &Path, clearing: &[PathBuf]) -> bool {
    let mut stack = vec![rel.to_path_buf()];
    let mut any = false;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(root.join(&dir)) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            let Ok(kind) = entry.file_type() else {
                return false;
            };
            let child = dir.join(entry.file_name());
            if kind.is_dir() {
                stack.push(child);
            } else if clearing.contains(&child) {
                any = true;
            } else {
                return false;
            }
        }
    }
    any
}

/// Refuse writing `rel` before anything is written: a link or a file
/// among its folders, or a folder where the file belongs. Paths in
/// `clearing` are removed first (an exact restore), so a file there
/// that blocks a folder, or a folder holding only cleared files,
/// is no refusal.
fn check_write(root: &Path, rel: &Path, clearing: &[PathBuf]) -> Result<(), String> {
    let mut at = root.to_path_buf();
    let mut ancestor = PathBuf::new();
    for part in rel.parent().into_iter().flat_map(Path::components) {
        ancestor.push(part);
        at.push(part);
        if clearing.contains(&ancestor) {
            continue;
        }
        if at.is_symlink() {
            return Err(format!(
                "{} is a link: remove it first, or files behind it would change",
                at.display()
            ));
        }
        if at.exists() && !at.is_dir() {
            return Err(format!("{} is a file here", at.display()));
        }
    }
    let dest = root.join(rel);
    if dest.is_dir() && !dest.is_symlink() && !folder_clears(root, rel, clearing) {
        return Err(format!("{} is a folder here", dest.display()));
    }
    Ok(())
}

fn refuse_unit() -> Result<(), String> {
    if std::env::var_os("H1_UNIT").is_some() {
        return Err("not allowed from a unit".into());
    }
    Ok(())
}
/// One writer thread: snapshots never run on the daemon's loop.
pub struct Writer {
    tx: mpsc::Sender<Job>,
    store: Arc<GitVersions>,
}

enum Job {
    Snapshot(
        Who,
        Paths,
        String,
        Option<mpsc::Sender<Result<VersionId, String>>>,
    ),
    Transcript(Who, String),
    Flush(mpsc::Sender<()>),
}

impl Writer {
    pub fn start(store: Arc<GitVersions>) -> Writer {
        Writer::start_with(store, |_| {})
    }

    /// `made` hears of every snapshot asked for, new version or not, on
    /// the writer's thread. It must not block: the daemon can be waiting
    /// for this thread in `flush`. A `start` or `end` snapshot that
    /// changed nothing is the one exception: it stays silent.
    pub fn start_with(store: Arc<GitVersions>, made: impl Fn(Made) + Send + 'static) -> Writer {
        let kept = Arc::clone(&store);
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                match job {
                    Job::Snapshot(who, paths, why, reply) => {
                        let taken = store.take(&who, paths, &why);
                        if let Ok(taken) = &taken {
                            let said: String = why
                                .lines()
                                .next()
                                .unwrap_or("snapshot")
                                .chars()
                                .take(120)
                                .collect();
                            let (why, diff, new) = match &taken.new {
                                Some((why, parent)) => (
                                    why.clone(),
                                    parent.as_ref().and_then(|p| store.diff(p, &taken.id).ok()),
                                    true,
                                ),
                                None => (mask(&said, &store.secrets), None, false),
                            };
                            if new || (said != "start" && said != "end") {
                                made(Made {
                                    who: who.clone(),
                                    id: taken.id.clone(),
                                    new,
                                    why,
                                    diff: diff.map(|d| d.chars().take(4000).collect()),
                                });
                            }
                        }
                        if let Some(reply) = reply {
                            let _ = reply.send(taken.map(|t| t.id));
                        }
                    }
                    Job::Transcript(who, text) => {
                        let _ = store.transcript(&who, &text);
                    }
                    Job::Flush(reply) => {
                        let _ = reply.send(());
                    }
                }
            }
        });
        Writer { tx, store: kept }
    }

    pub fn snapshot(&self, who: Who, paths: Paths, why: &str) {
        let _ = self
            .tx
            .send(Job::Snapshot(who, paths, why.to_owned(), None));
    }

    pub fn snapshot_wait(&self, who: Who, paths: Paths, why: &str) -> Result<VersionId, String> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Job::Snapshot(who, paths, why.to_owned(), Some(reply)))
            .map_err(|_| "version writer is gone".to_string())?;
        rx.recv()
            .map_err(|_| "version writer is gone".to_string())?
    }

    pub fn transcript(&self, who: Who, text: String) {
        let _ = self.tx.send(Job::Transcript(who, text));
    }

    /// What the previous attempt at this post changed, capped for a brief.
    pub fn predecessor_diff(&self, name: &str, attempt: u32) -> Option<String> {
        if attempt <= 1 {
            return None;
        }
        self.flush();
        let versions = self.store.log(&Who::new(name, attempt - 1)).ok()?;
        let newest = versions.first()?;
        let oldest = versions.last()?;
        // Diff from where the predecessor began: its newest "start" (a chain
        // can be reused). In a fork an unchanged "start" makes no commit;
        // then the oldest version's parent is the base.
        let start = versions
            .iter()
            .find(|v| v.why == "start" || v.why.starts_with("start: "));
        let from = match start {
            Some(v) => v.id.clone(),
            None => oldest.parent.clone()?,
        };
        let diff = self.store.diff(&from, &newest.id).ok()?;
        if diff.trim().is_empty() {
            return None;
        }
        const CAP: usize = 4000;
        if diff.len() <= CAP {
            return Some(diff);
        }
        let mut cut = CAP;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        Some(format!("{}\n[diff truncated]", &diff[..cut]))
    }

    /// Wait until everything queued so far is written.
    pub fn flush(&self) {
        let (reply, rx) = mpsc::channel();
        if self.tx.send(Job::Flush(reply)).is_ok() {
            let _ = rx.recv();
        }
    }
}
