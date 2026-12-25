//! The skill library: agent files kept exact in a private git repository.
//! Import copies; originals are never changed.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

type R<T> = Result<T, String>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Source {
    agent: String,
    path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meta {
    kind: String,
    name: String,
    base: String,
    agents: Vec<String>,
    sources: Vec<Source>,
    project: Option<String>,
    installed_from: Option<String>,
}

#[derive(Debug, Clone)]
struct Candidate {
    kind: String,
    name: String,
    agent: String,
    source: PathBuf,
    project: Option<String>,
    installed_from: Option<String>,
}

#[derive(Debug, Clone)]
struct Record {
    meta: Meta,
    refname: String,
    commit: String,
    tree: String,
}

struct Prepared {
    cand: Candidate,
    files: Vec<(String, PathBuf)>,
}

pub struct Library {
    home: PathBuf,
}

pub fn user_home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(crate::env::account().0))
}

fn io<T>(r: std::io::Result<T>) -> R<T> {
    r.map_err(|e| e.to_string())
}

fn abs(path: &Path) -> R<PathBuf> {
    std::path::absolute(path).map_err(|e| e.to_string())
}

impl Library {
    pub fn at(home: PathBuf) -> Self {
        Self { home }
    }

    fn dir(&self) -> PathBuf {
        self.home.join("library")
    }

    fn git_dir(&self) -> PathBuf {
        self.dir().join("items.git")
    }

    fn git_cmd(&self, work: Option<&Path>) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg(format!("--git-dir={}", self.git_dir().display()));
        if let Some(work) = work {
            cmd.arg(format!("--work-tree={}", work.display()));
        }
        cmd.args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=h1",
            "-c",
            "user.email=h1@localhost",
            "--literal-pathspecs",
        ]);
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_INDEX_FILE",
                self.dir().join(format!("index-{}", std::process::id())),
            )
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
        cmd
    }

    fn git(&self, work: Option<&Path>, args: &[&str]) -> R<Vec<u8>> {
        self.git_in(work, args, None)
    }

    fn git_in(&self, work: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> R<Vec<u8>> {
        let mut cmd = self.git_cmd(work);
        cmd.args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = io(cmd.spawn()).map_err(|e| format!("git: {e}"))?;
        if let Some(input) = input {
            io(child.stdin.take().unwrap().write_all(input))?;
        }
        let out = io(child.wait_with_output())?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(format!(
                "git {}: {}",
                args.first().copied().unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    fn git_text(&self, work: Option<&Path>, args: &[&str]) -> R<String> {
        Ok(String::from_utf8_lossy(&self.git(work, args)?)
            .trim_end()
            .to_string())
    }

    fn ensure(&self) -> R<()> {
        io(fs::create_dir_all(self.dir()))?;
        if !self.git_dir().exists() {
            let out = io(Command::new("git")
                .args(["init", "--bare", "-q"])
                .arg(self.git_dir())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output())?;
            if !out.status.success() {
                return Err(format!(
                    "git init: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        // Exact bytes: this outranks any .gitattributes inside a skill.
        let info = self.git_dir().join("info");
        io(fs::create_dir_all(&info))?;
        io(fs::write(
            info.join("attributes"),
            "* -text -eol -ident -filter -working-tree-encoding\n",
        ))?;
        let blobs = self.dir().join("blobs");
        if !blobs.exists() {
            io(fs::write(blobs, []))?;
        }
        Ok(())
    }

    fn records(&self) -> R<Vec<Record>> {
        if !self.git_dir().exists() {
            return Ok(Vec::new());
        }
        let text = self.git_text(
            None,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/h1/lib/",
            ],
        )?;
        let mut records = Vec::new();
        for line in text.lines().filter(|l| !l.is_empty()) {
            let (refname, commit) = line
                .split_once('\0')
                .ok_or_else(|| "bad library ref".to_string())?;
            let message = self.git_text(None, &["log", "-1", "--format=%B", commit])?;
            let meta_line = message
                .lines()
                .find_map(|l| l.strip_prefix("h1-meta: "))
                .ok_or_else(|| format!("{refname} has no library metadata"))?;
            let meta: Meta = serde_json::from_str(meta_line).map_err(|e| e.to_string())?;
            let tree = self.git_text(None, &["rev-parse", &format!("{commit}^{{tree}}")])?;
            records.push(Record {
                meta,
                refname: refname.to_string(),
                commit: commit.to_string(),
                tree,
            });
        }
        records.sort_by(|a, b| (&a.meta.kind, &a.meta.name).cmp(&(&b.meta.kind, &b.meta.name)));
        Ok(records)
    }

    fn need_records(&self) -> R<Vec<Record>> {
        let records = self.records()?;
        if records.is_empty() {
            return Err("there is no library yet: run `h1 lib import`".into());
        }
        Ok(records)
    }

    fn find(&self, name: &str) -> R<Record> {
        let records = self.need_records()?;
        let (kind, wanted) = match name.split_once('/') {
            Some((k, rest)) if is_kind(k) => (Some(k), rest),
            _ => (None, name),
        };
        let found: Vec<_> = records
            .into_iter()
            .filter(|r| r.meta.name == wanted && kind.is_none_or(|k| r.meta.kind == k))
            .collect();
        match found.len() {
            1 => Ok(found.into_iter().next().unwrap()),
            0 => Err(format!("no library record named {name}")),
            _ => Err(format!(
                "{name} is more than one record: {}",
                found
                    .iter()
                    .map(|r| format!("{}/{}", r.meta.kind, r.meta.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    fn entries(&self, tree: &str) -> R<Vec<(String, String, String)>> {
        // mode, object id, path
        let raw = self.git(None, &["ls-tree", "-r", "-z", tree])?;
        let mut out = Vec::new();
        for item in raw.split(|b| *b == 0).filter(|i| !i.is_empty()) {
            let text = String::from_utf8_lossy(item);
            let (head, path) = text
                .split_once('\t')
                .ok_or_else(|| "bad library tree".to_string())?;
            let mut parts = head.split_whitespace();
            let mode = parts.next().unwrap_or("").to_string();
            let _kind = parts.next();
            let oid = parts.next().unwrap_or("").to_string();
            out.push((mode, oid, path.to_string()));
        }
        Ok(out)
    }

    fn append_blobs(&self, tree: &str) -> R<()> {
        let path = self.dir().join("blobs");
        let old = io(fs::read(&path)).unwrap_or_default();
        let mut seen: HashSet<[u8; 20]> = old.as_chunks::<20>().0.iter().copied().collect();
        let mut add = Vec::new();
        for (_mode, oid, _path) in self.entries(tree)? {
            if oid.len() != 40 {
                continue;
            }
            let mut bytes = [0u8; 20];
            for i in 0..20 {
                bytes[i] =
                    u8::from_str_radix(&oid[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
            }
            if seen.insert(bytes) {
                add.extend_from_slice(&bytes);
            }
        }
        if !add.is_empty() {
            let mut file = io(fs::OpenOptions::new().append(true).open(path))?;
            io(file.write_all(&add))?;
        }
        Ok(())
    }

    fn commit(&self, tree: &str, parent: Option<&Record>, meta: &Meta) -> R<Record> {
        let subject = format!("import {} {}", meta.kind, meta.name);
        let meta_line = format!(
            "h1-meta: {}",
            serde_json::to_string(meta).map_err(|e| e.to_string())?
        );
        let mut args = vec!["commit-tree", tree];
        if let Some(parent) = parent {
            args.extend(["-p", &parent.commit]);
        }
        args.extend(["-m", &subject, "-m", &meta_line]);
        let commit = self.git_text(None, &args)?;
        let refname = format!("refs/h1/lib/{}/{}", meta.kind, encode_ref(&meta.name));
        self.git(None, &["update-ref", &refname, &commit])?;
        Ok(Record {
            meta: meta.clone(),
            refname,
            commit,
            tree: tree.to_string(),
        })
    }

    fn write_tree(&self, prepared: &Prepared) -> R<String> {
        let source = &prepared.cand.source;
        let root = if io(fs::metadata(source))?.is_dir() {
            source.clone()
        } else {
            source.parent().unwrap_or(Path::new("/")).to_path_buf()
        };
        let index = self.dir().join(format!("index-{}", std::process::id()));
        let _ = fs::remove_file(&index);
        self.git(Some(&root), &["read-tree", "--empty"])?;
        // -f: a .gitignore inside a skill must not drop its files.
        let mut args: Vec<&str> = vec!["add", "-f", "--"];
        let mut linked = Vec::new();
        for (rel, path) in &prepared.files {
            // Where the file is not at its own name, git would add the link.
            if *path == root.join(rel) {
                args.push(rel);
            } else {
                linked.push((rel, path));
            }
        }
        if args.len() > 3 {
            self.git(Some(&root), &args)?;
        }
        for (rel, path) in linked {
            let (mode, _) = self.file_entry(path)?;
            let oid = self.git_text(
                None,
                &[
                    "hash-object",
                    "-w",
                    "--no-filters",
                    "--",
                    &path.display().to_string(),
                ],
            )?;
            let info = format!("{mode},{oid},{rel}");
            self.git(
                Some(&root),
                &["update-index", "--add", "--cacheinfo", &info],
            )?;
        }
        let tree = self.git_text(Some(&root), &["write-tree"])?;
        let _ = fs::remove_file(index);
        Ok(tree)
    }

    pub fn import(&self, home: &Path, paths: &[PathBuf], dry_run: bool) -> R<Vec<String>> {
        let mut notes = Vec::new();
        let candidates = collect(home, paths, &mut notes)?;
        let mut prepared = Vec::new();
        for cand in candidates {
            if let Some(p) = prepare(home, cand, &mut notes)? {
                prepared.push(p);
            }
        }
        if dry_run {
            let mut lines = notes;
            for p in &prepared {
                lines.push(format!(
                    "would import {} {} ({}) from {}",
                    p.cand.kind,
                    p.cand.name,
                    p.cand.agent,
                    p.cand.source.display()
                ));
            }
            if prepared.is_empty() {
                lines.push("nothing to import".into());
            }
            return Ok(lines);
        }
        self.ensure()?;
        let _lock = Lock::take(&self.dir())?;
        let mut records = self.records()?;
        let mut lines = notes;
        let (mut imported, mut unchanged) = (0usize, 0usize);
        for p in &prepared {
            let tree = self.write_tree(p)?;
            let same: Vec<usize> = records
                .iter()
                .enumerate()
                .filter(|(_, r)| r.meta.kind == p.cand.kind && r.meta.base == p.cand.name)
                .map(|(i, _)| i)
                .collect();
            // Equal folders across agents are one record listing every agent.
            if let Some(&i) = same.iter().find(|&&i| records[i].tree == tree) {
                let mut meta = records[i].meta.clone();
                let before = meta.clone();
                merge_source(&mut meta, p);
                if meta.sources == before.sources && meta.agents == before.agents {
                    unchanged += 1;
                    lines.push(format!(
                        "unchanged {} {} ({})",
                        meta.kind, meta.name, p.cand.agent
                    ));
                } else {
                    let record = self.commit(&tree, Some(&records[i].clone()), &meta)?;
                    lines.push(format!(
                        "imported {} {} ({})",
                        meta.kind, meta.name, p.cand.agent
                    ));
                    records[i] = record;
                    imported += 1;
                }
                // Its differing copy elsewhere is no longer this file.
                let at = source_of(p);
                for &j in same.iter().filter(|&&j| j != i) {
                    let mut meta = records[j].meta.clone();
                    let had = meta.sources.len();
                    meta.sources.retain(|s| !replaces(&at, s));
                    if meta.sources.len() != had {
                        meta.agents = agents_of(&meta.sources);
                        let old_tree = records[j].tree.clone();
                        records[j] = self.commit(&old_tree, Some(&records[j].clone()), &meta)?;
                    }
                }
                self.append_blobs(&tree)?;
                continue;
            }
            // This agent already has a differing copy of its own: update it,
            // unless the base record is shared with agents still on the old copy.
            let at = source_of(p);
            // Its own path first: a source that is gone may be another file's.
            let holds =
                |i: &usize, f: &dyn Fn(&Source) -> bool| records[*i].meta.sources.iter().any(f);
            let own = same
                .iter()
                .copied()
                .find(|i| holds(i, &|s| *s == at))
                .or_else(|| {
                    same.iter()
                        .copied()
                        .find(|i| holds(i, &|s| replaces(&at, s)))
                });
            if let Some(i) = own {
                if records[i].meta.sources.len() == 1 {
                    let mut meta = records[i].meta.clone();
                    meta.sources = vec![source_of(p)];
                    meta.agents = vec![p.cand.agent.clone()];
                    meta.project = p.cand.project.clone();
                    meta.installed_from = p.cand.installed_from.clone();
                    let record = self.commit(&tree, Some(&records[i].clone()), &meta)?;
                    lines.push(format!(
                        "imported {} {} ({})",
                        meta.kind, meta.name, p.cand.agent
                    ));
                    records[i] = record;
                    imported += 1;
                    self.append_blobs(&tree)?;
                    continue;
                }
                // It split from the shared copy: the base keeps the other agents.
                let mut meta = records[i].meta.clone();
                meta.sources.retain(|s| !replaces(&at, s));
                meta.agents = agents_of(&meta.sources);
                let old_tree = records[i].tree.clone();
                let record = self.commit(&old_tree, Some(&records[i].clone()), &meta)?;
                records[i] = record;
            }
            // A record every source has left is taken up again by its name.
            let left = format!("{}@{}", p.cand.name, p.cand.agent);
            let left = same
                .iter()
                .copied()
                .find(|&i| records[i].meta.sources.is_empty() && records[i].meta.name == left);
            let name = if same.is_empty() {
                p.cand.name.clone()
            } else {
                // Differing copies stay side by side as name and name@agent.
                let wanted = format!("{}@{}", p.cand.name, p.cand.agent);
                if left.is_none()
                    && records
                        .iter()
                        .any(|r| r.meta.kind == p.cand.kind && r.meta.name == wanted)
                {
                    let mut n = 2;
                    loop {
                        let next = format!("{wanted}-{n}");
                        if !records
                            .iter()
                            .any(|r| r.meta.kind == p.cand.kind && r.meta.name == next)
                        {
                            break next;
                        }
                        n += 1;
                    }
                } else {
                    wanted
                }
            };
            let meta = Meta {
                kind: p.cand.kind.clone(),
                name,
                base: p.cand.name.clone(),
                agents: vec![p.cand.agent.clone()],
                sources: vec![source_of(p)],
                project: p.cand.project.clone(),
                installed_from: p.cand.installed_from.clone(),
            };
            let parent = left.map(|i| records[i].clone());
            let record = self.commit(&tree, parent.as_ref(), &meta)?;
            lines.push(format!(
                "imported {} {} ({})",
                meta.kind, meta.name, p.cand.agent
            ));
            match left {
                Some(i) => records[i] = record,
                None => records.push(record),
            }
            imported += 1;
            self.append_blobs(&tree)?;
        }
        if imported > 0 {
            // Pack once, at the end of the import.
            self.git(None, &["repack", "-a", "-d", "-q"])?;
        }
        let left = lines.iter().filter(|l| l.starts_with("left out")).count();
        lines.push(format!(
            "{imported} imported, {unchanged} unchanged, {left} left out"
        ));
        Ok(lines)
    }

    pub fn ls(&self, kind: Option<&str>, agent: Option<&str>) -> R<Vec<String>> {
        let records = self.need_records()?;
        let mut bases: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for r in &records {
            *bases.entry((&r.meta.kind, &r.meta.base)).or_default() += 1;
        }
        let mut lines = Vec::new();
        for r in &records {
            if kind.is_some_and(|k| k != r.meta.kind)
                || agent.is_some_and(|a| !r.meta.agents.iter().any(|x| x == a))
            {
                continue;
            }
            let differs = bases[&(r.meta.kind.as_str(), r.meta.base.as_str())] > 1;
            lines.push(format!(
                "{} {} agents={}{} sources={}",
                r.meta.kind,
                r.meta.name,
                r.meta.agents.join(","),
                if differs { " differs" } else { "" },
                r.meta
                    .sources
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        Ok(lines)
    }

    pub fn show(&self, name: &str) -> R<Vec<String>> {
        let record = self.find(name)?;
        let meta = &record.meta;
        let mut lines = vec![
            format!("{} {}", meta.kind, meta.name),
            format!("agents: {}", meta.agents.join(", ")),
        ];
        if let Some(project) = &meta.project {
            lines.push(format!("project: {project}"));
        }
        if let Some(from) = &meta.installed_from {
            lines.push(format!("installed from: {from}"));
        }
        for source in &meta.sources {
            lines.push(format!("source ({}): {}", source.agent, source.path));
        }
        let entries = self.entries(&record.tree)?;
        for (mode, oid, path) in &entries {
            let size = self
                .git_text(None, &["cat-file", "-s", oid])
                .unwrap_or_default();
            lines.push(format!("{mode} {size:>8} {path}"));
        }
        // Print the record itself: its one file, or a skill's SKILL.md.
        let main = if entries.len() == 1 {
            entries.first()
        } else {
            entries.iter().find(|(_, _, p)| p == "SKILL.md")
        };
        if let Some((_mode, oid, _path)) = main {
            let bytes = self.git(None, &["cat-file", "-p", oid])?;
            if let Ok(text) = String::from_utf8(bytes) {
                lines.push(String::new());
                lines.extend(text.lines().map(str::to_string));
            }
        }
        Ok(lines)
    }

    pub fn log(&self, name: &str) -> R<Vec<String>> {
        let record = self.find(name)?;
        let text = self.git_text(
            None,
            &["log", "--date=short", "--format=%h %ad %s", &record.refname],
        )?;
        Ok(text.lines().map(str::to_string).collect())
    }

    pub fn export(&self, name: Option<&str>, all: bool, dir: &Path) -> R<Vec<String>> {
        let records = if all {
            self.need_records()?
        } else {
            vec![self.find(name.unwrap_or(""))?]
        };
        let dir = abs(dir)?;
        let mut jobs = Vec::new();
        for record in &records {
            let root = if all {
                dir.join(&record.meta.kind)
                    .join(safe_name(&record.meta.name)?)
            } else {
                dir.join(safe_name(&record.meta.name)?)
            };
            for (mode, oid, path) in self.entries(&record.tree)? {
                let dest = root.join(safe_rel(&path)?);
                if fs::symlink_metadata(&dest).is_ok() {
                    return Err(format!(
                        "{} already exists; not overwriting",
                        dest.display()
                    ));
                }
                jobs.push((mode, oid, dest));
            }
        }
        for (mode, oid, dest) in &jobs {
            if let Some(parent) = dest.parent() {
                io(fs::create_dir_all(parent))?;
            }
            let bytes = self.git(None, &["cat-file", "-p", oid])?;
            if mode == "120000" {
                let target = String::from_utf8_lossy(&bytes).to_string();
                io(std::os::unix::fs::symlink(&target, dest))?;
            } else {
                io(fs::write(dest, &bytes))?;
                let perm = if mode == "100755" { 0o755 } else { 0o644 };
                io(fs::set_permissions(dest, fs::Permissions::from_mode(perm)))?;
            }
        }
        Ok(records
            .iter()
            .map(|r| {
                let root = if all {
                    dir.join(&r.meta.kind).join(&r.meta.name)
                } else {
                    dir.join(&r.meta.name)
                };
                format!(
                    "exported {} {} to {}",
                    r.meta.kind,
                    r.meta.name,
                    root.display()
                )
            })
            .collect())
    }

    pub fn verify(&self, home: &Path) -> R<(Vec<String>, bool)> {
        let records = self.need_records()?;
        let mut lines = Vec::new();
        let mut ok = true;
        if let Err(e) = self.git(None, &["fsck", "--no-dangling", "--strict"]) {
            lines.push(format!("bad library: {e}"));
            ok = false;
        }
        for record in &records {
            let stored: BTreeMap<String, (String, String)> = self
                .entries(&record.tree)?
                .into_iter()
                .map(|(mode, oid, path)| (path, (mode, oid)))
                .collect();
            for source in &record.meta.sources {
                let cand = Candidate {
                    kind: record.meta.kind.clone(),
                    name: record.meta.base.clone(),
                    agent: source.agent.clone(),
                    source: PathBuf::from(&source.path),
                    project: record.meta.project.clone(),
                    installed_from: record.meta.installed_from.clone(),
                };
                let label = format!(
                    "{} {} ({}) {}",
                    record.meta.kind, record.meta.name, source.agent, source.path
                );
                if fs::symlink_metadata(&cand.source).is_err() {
                    lines.push(format!("missing {label}"));
                    ok = false;
                    continue;
                }
                let mut notes = Vec::new();
                let prepared = prepare(home, cand, &mut notes)?;
                let Some(prepared) = prepared else {
                    lines.push(format!("changed {label}: now left out"));
                    ok = false;
                    continue;
                };
                let mut current = BTreeMap::new();
                for (rel, path) in &prepared.files {
                    current.insert(rel.clone(), self.file_entry(path)?);
                }
                if current == stored {
                    lines.push(format!("ok {label}"));
                } else {
                    lines.push(format!("changed {label}"));
                    ok = false;
                }
            }
        }
        Ok((lines, ok))
    }

    fn file_entry(&self, path: &Path) -> R<(String, String)> {
        let md = io(fs::symlink_metadata(path))?;
        if md.file_type().is_symlink() {
            let target = io(fs::read_link(path))?;
            let oid = String::from_utf8_lossy(&self.git_in(
                None,
                &["hash-object", "--no-filters", "--stdin"],
                Some(target.as_os_str().as_encoded_bytes()),
            )?)
            .trim()
            .to_string();
            Ok(("120000".into(), oid))
        } else {
            // As git does: only the owner's run bit counts.
            let mode = if md.permissions().mode() & 0o100 != 0 {
                "100755"
            } else {
                "100644"
            };
            let oid = self.git_text(
                None,
                &[
                    "hash-object",
                    "--no-filters",
                    "--",
                    &path.display().to_string(),
                ],
            )?;
            Ok((mode.into(), oid))
        }
    }
}

struct Lock(PathBuf);

impl Lock {
    fn take(dir: &Path) -> R<Self> {
        let path = dir.join(".lock");
        for _ in 0..200 {
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(format!("library is locked: {}", path.display()))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn is_kind(kind: &str) -> bool {
    matches!(
        kind,
        "skill" | "command" | "instructions" | "spec" | "custom"
    )
}

fn encode_ref(name: &str) -> String {
    let mut out = String::new();
    for (i, b) in name.bytes().enumerate() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'@')
            || (b == b'.' && i > 0 && i + 1 < name.len() && name.as_bytes()[i - 1] != b'.');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if out.is_empty() || out.ends_with(".lock") {
        out.push_str("%2E");
    }
    out
}

fn safe_name(name: &str) -> R<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!("bad record name {name}"));
        }
        out.push(part);
    }
    Ok(out)
}

fn safe_rel(path: &str) -> R<PathBuf> {
    let mut out = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(p) => out.push(p),
            _ => return Err(format!("bad path in library: {path}")),
        }
    }
    Ok(out)
}

fn source_of(p: &Prepared) -> Source {
    Source {
        agent: p.cand.agent.clone(),
        path: p.cand.source.display().to_string(),
    }
}

fn agents_of(sources: &[Source]) -> Vec<String> {
    let mut agents: Vec<String> = sources.iter().map(|s| s.agent.clone()).collect();
    agents.sort();
    agents.dedup();
    agents
}

/// Whether `new` takes the place of `old`: the same agent's file, still at
/// its path or moved from one that is gone. Another file of the same name
/// (an agent's `agents/x.md` and `rules/x.md`) is its own source.
fn replaces(new: &Source, old: &Source) -> bool {
    new.agent == old.agent && (new.path == old.path || fs::symlink_metadata(&old.path).is_err())
}

fn merge_source(meta: &mut Meta, p: &Prepared) {
    let source = source_of(p);
    meta.sources.retain(|old| !replaces(&source, old));
    meta.sources.push(source);
    meta.sources
        .sort_by(|a, b| (&a.agent, &a.path).cmp(&(&b.agent, &b.path)));
    meta.agents = agents_of(&meta.sources);
}

struct Collection {
    root: PathBuf,
    kind: &'static str,
    agent: &'static str,
    folders: bool,
}

fn collections(home: &Path) -> Vec<Collection> {
    let c = |root: PathBuf, kind, agent, folders| Collection {
        root,
        kind,
        agent,
        folders,
    };
    vec![
        c(home.join(".claude/skills"), "skill", "claude", true),
        c(home.join(".agents/skills"), "skill", "agents", true),
        c(home.join(".pi/agent/skills"), "skill", "pi", true),
        c(home.join(".codex/skills"), "skill", "codex", true),
        c(home.join(".claude/commands"), "command", "claude", false),
        c(home.join(".pi/agent/prompts"), "command", "pi", false),
        c(home.join(".codex/prompts"), "command", "codex", false),
        c(home.join(".claude/agents"), "custom", "claude", false),
        c(home.join(".claude/rules"), "custom", "claude", false),
        c(
            home.join(".claude/output-styles"),
            "custom",
            "claude",
            false,
        ),
        c(home.join(".codex/agents"), "custom", "codex", false),
        c(home.join(".pi/agent/agents"), "custom", "pi", false),
    ]
}

fn instruction_files(home: &Path) -> Vec<(PathBuf, &'static str)> {
    vec![
        (home.join(".claude/CLAUDE.md"), "claude"),
        (home.join(".agents/AGENTS.md"), "agents"),
        (home.join(".pi/agent/AGENTS.md"), "pi"),
        (home.join(".codex/AGENTS.md"), "codex"),
    ]
}

fn sorted_entries(dir: &Path) -> R<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = io(fs::read_dir(dir))?
        .map(|e| io(e).map(|e| e.path()))
        .collect::<R<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

fn stem_name(rel: &Path) -> String {
    let mut parts = Vec::new();
    for part in rel.components() {
        if let Component::Normal(p) = part {
            parts.push(p.to_string_lossy().to_string());
        }
    }
    if let Some(last) = parts.last_mut() {
        for ext in [".md", ".toml", ".txt"] {
            if let Some(stem) = last.strip_suffix(ext) {
                *last = stem.to_string();
                break;
            }
        }
    }
    parts.join("/")
}

fn candidate(kind: &str, name: String, agent: &str, source: PathBuf) -> Candidate {
    Candidate {
        kind: kind.to_string(),
        name,
        agent: agent.to_string(),
        source,
        project: None,
        installed_from: None,
    }
}

fn enumerate_collection(coll: &Collection, notes: &mut Vec<String>) -> R<Vec<Candidate>> {
    let mut out = Vec::new();
    if !coll.root.exists() {
        return Ok(out);
    }
    if coll.folders {
        for path in sorted_entries(&coll.root)? {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if name == ".system" {
                notes.push(format!(
                    "left out {}: bundled skills belong to their updater",
                    path.display()
                ));
            } else if fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                out.push(candidate(coll.kind, name, coll.agent, path));
            } else {
                notes.push(format!("left out {}: not a skill folder", path.display()));
            }
        }
    } else {
        let mut files = Vec::new();
        walk_files(&coll.root, &mut files, notes)?;
        for path in files {
            let rel = path.strip_prefix(&coll.root).unwrap_or(&path);
            out.push(candidate(coll.kind, stem_name(rel), coll.agent, path));
        }
    }
    Ok(out)
}

fn walk_files(dir: &Path, out: &mut Vec<PathBuf>, notes: &mut Vec<String>) -> R<()> {
    for path in sorted_entries(dir)? {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let md = io(fs::symlink_metadata(&path))?;
        if md.is_dir() {
            if matches!(name.as_str(), ".git" | "node_modules" | ".venv") {
                notes.push(format!(
                    "left out {}: {}",
                    path.display(),
                    skip_dir_reason(&name)
                ));
            } else {
                walk_files(&path, out, notes)?;
            }
        } else if md.is_file() || md.file_type().is_symlink() {
            out.push(path);
        }
    }
    Ok(())
}

fn skip_dir_reason(name: &str) -> &'static str {
    if name == ".git" {
        "a folder with its own .git"
    } else {
        "a rebuildable folder"
    }
}

fn scan(home: &Path, only: Option<&Path>, notes: &mut Vec<String>) -> R<Vec<Candidate>> {
    let inside = |path: &Path| only.is_none_or(|only| path.starts_with(only));
    // Owned by an updater, or pointed at by settings: listed, left alone.
    for (path, why) in [
        (
            home.join(".claude/plugins"),
            "plugins belong to their updater",
        ),
        (
            home.join(".pi/agent/packages"),
            "pi packages belong to their updater",
        ),
        (
            home.join(".pi/agent/extensions"),
            "settings point at pi extensions by path",
        ),
        (
            home.join(".claude/hooks"),
            "settings point at hooks by path",
        ),
    ] {
        if path.exists() && inside(&path) {
            notes.push(format!("left out {}: {why}", path.display()));
        }
    }
    for path in [
        home.join(".claude.json"),
        home.join(".claude/.credentials.json"),
        home.join(".claude/settings.json"),
        home.join(".claude/settings.local.json"),
        home.join(".codex/auth.json"),
        home.join(".codex/config.toml"),
        home.join(".pi/agent/auth.json"),
        home.join(".pi/agent/settings.json"),
        home.join(".pi/agent/models.json"),
    ] {
        if path.exists() && inside(&path) {
            notes.push(format!(
                "left out {}: credentials or settings never go in",
                path.display()
            ));
        }
    }
    let mut out = Vec::new();
    for coll in collections(home) {
        if inside(&coll.root) {
            out.extend(enumerate_collection(&coll, notes)?);
        }
    }
    for (path, agent) in instruction_files(home) {
        if path.exists() && inside(&path) {
            out.push(candidate("instructions", agent.to_string(), agent, path));
        }
    }
    Ok(out)
}

fn infer_agent(path: &Path) -> &'static str {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if parts.iter().any(|p| p == ".claude") {
        "claude"
    } else if parts.iter().any(|p| p == ".codex") {
        "codex"
    } else if parts.iter().any(|p| p == ".pi") {
        "pi"
    } else if parts.iter().any(|p| p == ".agents") {
        "agents"
    } else {
        "local"
    }
}

fn explicit(home: &Path, path: &Path, notes: &mut Vec<String>) -> R<Vec<Candidate>> {
    let path = abs(path)?;
    if fs::symlink_metadata(&path).is_err() {
        return Err(format!("{} does not exist", path.display()));
    }
    let containers = [
        home.to_path_buf(),
        home.join(".claude"),
        home.join(".agents"),
        home.join(".pi/agent"),
        home.join(".codex"),
    ];
    if containers.contains(&path) {
        return scan(home, Some(&path), notes);
    }
    for coll in collections(home) {
        if path == coll.root {
            return enumerate_collection(&coll, notes);
        }
        if let Ok(rel) = path.strip_prefix(&coll.root) {
            if coll.folders {
                let first = rel.components().next().ok_or("empty path")?;
                let source = coll.root.join(first.as_os_str());
                let name = first.as_os_str().to_string_lossy().to_string();
                return Ok(vec![candidate(coll.kind, name, coll.agent, source)]);
            }
            if fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                let mut files = Vec::new();
                walk_files(&path, &mut files, notes)?;
                return Ok(files
                    .into_iter()
                    .map(|f| {
                        let rel = f.strip_prefix(&coll.root).unwrap_or(&f);
                        candidate(coll.kind, stem_name(rel), coll.agent, f)
                    })
                    .collect());
            }
            return Ok(vec![candidate(coll.kind, stem_name(rel), coll.agent, path)]);
        }
    }
    let agent = infer_agent(&path);
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    if name == "SKILL.md"
        && let Some(parent) = path.parent()
    {
        let skill = parent
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        return Ok(vec![candidate("skill", skill, agent, parent.to_path_buf())]);
    }
    if fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
        let kind = if path.join("SKILL.md").exists() {
            "skill"
        } else {
            "spec"
        };
        Ok(vec![candidate(kind, name, agent, path)])
    } else if matches!(name.as_str(), "CLAUDE.md" | "AGENTS.md") {
        let record = if agent == "local" {
            name.trim_end_matches(".md").to_lowercase()
        } else {
            agent.to_string()
        };
        Ok(vec![candidate("instructions", record, agent, path)])
    } else {
        Ok(vec![candidate("spec", name, agent, path)])
    }
}

fn project_of(source: &Path) -> Option<PathBuf> {
    let start = source.parent()?;
    start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

fn git_tracked(root: &Path, source: &Path) -> bool {
    let Ok(rel) = source.strip_prefix(root) else {
        return false;
    };
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--", &rel.display().to_string()])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output();
    out.is_ok_and(|o| o.status.success() && !o.stdout.is_empty())
}

fn collect(home: &Path, paths: &[PathBuf], notes: &mut Vec<String>) -> R<Vec<Candidate>> {
    let home = abs(home)?;
    let mut out = Vec::new();
    if paths.is_empty() {
        out = scan(&home, None, notes)?;
    } else {
        for path in paths {
            out.extend(explicit(&home, path, notes)?);
        }
    }
    let mut kept = Vec::new();
    for mut cand in out {
        cand.source = abs(&cand.source)?;
        if fs::symlink_metadata(&cand.source).is_ok_and(|m| m.file_type().is_symlink()) {
            cand.installed_from = fs::canonicalize(&cand.source)
                .ok()
                .map(|p| p.display().to_string());
        }
        if let Some(root) = project_of(&cand.source) {
            // A file git tracks stays in its repository.
            if git_tracked(&root, &cand.source) {
                notes.push(format!(
                    "left out {}: tracked in the git repository at {}",
                    cand.source.display(),
                    root.display()
                ));
                continue;
            }
            if !cand.source.starts_with(&home) {
                cand.project = Some(root.display().to_string());
            }
        }
        kept.push(cand);
    }
    kept.sort_by(|a, b| {
        (&a.kind, &a.name, &a.agent, &a.source).cmp(&(&b.kind, &b.name, &b.agent, &b.source))
    });
    kept.dedup_by(|a, b| {
        a.kind == b.kind && a.name == b.name && a.agent == b.agent && a.source == b.source
    });
    Ok(kept)
}

fn secret_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(
        lower.as_str(),
        "auth.json"
            | ".credentials.json"
            | "credentials.json"
            | ".claude.json"
            | "settings.json"
            | "settings.local.json"
            | "config.toml"
            | "mcp.json"
            | "models.json"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
    ) || lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".env")
        || [".key", ".pem", ".p12", ".pfx", ".keystore"]
            .iter()
            .any(|ext| lower.ends_with(ext))
}

fn forbidden(path: &Path, home: &Path) -> Option<&'static str> {
    if !path.starts_with(home) {
        return None;
    }
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    let has = |seq: &[&str]| {
        parts
            .windows(seq.len())
            .any(|w| w.iter().map(String::as_str).collect::<Vec<_>>() == seq)
    };
    if has(&[".claude", "plugins"]) {
        Some("plugins belong to their updater")
    } else if has(&[".pi", "agent", "packages"]) {
        Some("pi packages belong to their updater")
    } else if has(&[".pi", "agent", "extensions"]) {
        Some("settings point at pi extensions by path")
    } else if has(&[".claude", "hooks"]) {
        Some("settings point at hooks by path")
    } else if has(&[".codex", "skills", ".system"]) {
        Some("bundled skills belong to their updater")
    } else {
        None
    }
}

fn line_has_key(line: &str) -> bool {
    if crate::env::is_secret("", line) {
        return true;
    }
    // The shapes env::is_secret knows, applied to every word.
    for token in line.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '`'
            )
    }) {
        let token = token.trim_end_matches('.');
        if token.is_empty() {
            continue;
        }
        let mut words = vec![token];
        if let Some((_, rest)) = token.rsplit_once('=') {
            words.push(rest);
        }
        if let Some((_, rest)) = token.rsplit_once(':') {
            words.push(rest);
        }
        if words.iter().any(|w| crate::env::is_secret("", w)) {
            return true;
        }
    }
    false
}

fn prepare(home: &Path, cand: Candidate, notes: &mut Vec<String>) -> R<Option<Prepared>> {
    let home = abs(home)?;
    if let Some(why) = forbidden(&cand.source, &home) {
        notes.push(format!("left out {}: {why}", cand.source.display()));
        return Ok(None);
    }
    let mut files = Vec::new();
    let Ok(md) = fs::metadata(&cand.source) else {
        notes.push(format!(
            "left out {}: a link to nothing",
            cand.source.display()
        ));
        return Ok(None);
    };
    if md.is_dir() {
        if fs::symlink_metadata(cand.source.join(".git")).is_ok() {
            notes.push(format!(
                "left out {}: a folder with its own .git",
                cand.source.display()
            ));
            return Ok(None);
        }
        collect_files(&home, &cand.source, "", &mut files, notes)?;
    } else {
        let name = cand
            .source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        // A linked file is kept by its text, as a linked skill folder is.
        let real = io(fs::canonicalize(&cand.source))?;
        let target = real.file_name().unwrap_or_default().to_string_lossy();
        if secret_name(&name) || secret_name(&target) {
            notes.push(format!(
                "left out {}: credentials or settings never go in",
                cand.source.display()
            ));
            return Ok(None);
        }
        if let Some(why) = forbidden(&real, &home) {
            notes.push(format!("left out {}: {why}", cand.source.display()));
            return Ok(None);
        }
        let linked = fs::symlink_metadata(&cand.source).is_ok_and(|m| m.is_symlink());
        files.push((name, if linked { real } else { cand.source.clone() }));
    }
    if files.is_empty() {
        notes.push(format!(
            "left out {}: nothing in it may go in",
            cand.source.display()
        ));
        return Ok(None);
    }
    files.sort();
    // A key in the text keeps the whole record out; report file and line only.
    for (rel, path) in &files {
        let md = io(fs::symlink_metadata(path))?;
        if !md.is_file() {
            continue;
        }
        let bytes = io(fs::read(path))?;
        for (i, line) in bytes.split(|b| *b == b'\n').enumerate() {
            if line_has_key(&String::from_utf8_lossy(line)) {
                notes.push(format!(
                    "left out {}: a possible key in {rel} line {}",
                    cand.source.display(),
                    i + 1
                ));
                return Ok(None);
            }
        }
    }
    Ok(Some(Prepared { cand, files }))
}

fn collect_files(
    home: &Path,
    dir: &Path,
    prefix: &str,
    files: &mut Vec<(String, PathBuf)>,
    notes: &mut Vec<String>,
) -> R<()> {
    for path in sorted_entries(dir)? {
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            notes.push(format!("left out {}: non-UTF-8 name", path.display()));
            continue;
        };
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if name == ".git" {
            notes.push(format!(
                "left out {}: a folder with its own .git",
                path.display()
            ));
            continue;
        }
        if secret_name(&name) {
            notes.push(format!(
                "left out {}: credentials or settings never go in",
                path.display()
            ));
            continue;
        }
        if let Some(why) = forbidden(&path, home) {
            notes.push(format!("left out {}: {why}", path.display()));
            continue;
        }
        let md = io(fs::symlink_metadata(&path))?;
        if md.file_type().is_symlink() || md.is_file() {
            files.push((rel, path));
        } else if md.is_dir() {
            if matches!(name.as_str(), "node_modules" | ".venv") {
                notes.push(format!("left out {}: a rebuildable folder", path.display()));
            } else {
                collect_files(home, &path, &rel, files, notes)?;
            }
        } else {
            notes.push(format!("left out {}: not a regular file", path.display()));
        }
    }
    Ok(())
}

// Keep the set type used even if a future edit drops a use above.
#[allow(dead_code)]
fn _unused(_: BTreeSet<String>) {}
