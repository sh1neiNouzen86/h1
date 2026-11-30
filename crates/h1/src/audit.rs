//! `h1 audit`: did the helpers of a run stay inside the files they were given?
//!
//! A harness may declare `owns = ["crates/x/**", "docs/x.md"]` (globs, relative to the repository
//! root) and `done_when = "cargo test -p x"`. The run manifest keeps both. `audit` reads what changed
//! in the working tree (`git status`) and says which harness owns each changed file, which files
//! nobody owns, and which several harnesses claim. With `--accept` it also runs each `done_when`.
//!
//! What this can and cannot prove: git shows that a file changed, not who changed it. A file owned
//! by one harness is attributed to it; a file nobody owns is a violation by somebody; a file claimed
//! by two harnesses is reported as shared so the claims can be made disjoint. Only a run where every
//! helper has its own tree could say more.

use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use clap::Args;

use crate::{
    battleplan::manifest::{self, Manifest, Node},
    lifecycle::parse_duration,
    session,
};

#[derive(Debug, Args)]
pub(crate) struct AuditArgs {
    /// The run to audit (see `h1 runs`).
    #[arg(long, value_name = "RUN")]
    run: String,
    /// The git working tree to look at. `owns` globs are relative to its top level.
    #[arg(long, default_value = ".", value_name = "DIR")]
    root: PathBuf,
    /// Also run each harness's `done_when` command in the root and report pass or fail.
    #[arg(long)]
    accept: bool,
    /// Give each `done_when` command this long (10s, 5m, 1h, or seconds).
    #[arg(long, default_value = "5m", value_name = "TIME", value_parser = parse_duration)]
    timeout: Duration,
}

/// One token of a path glob.
#[derive(Clone, Copy, PartialEq)]
enum Piece {
    Lit(char),
    /// `?`: one character that is not `/`.
    One,
    /// `*`: any run of characters that are not `/`.
    Star,
    /// `**`: any run of characters, `/` included.
    Deep,
    /// `**/`: zero or more whole directories.
    DeepDir,
}

fn pieces(pattern: &str) -> Vec<Piece> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        match chars[at] {
            '*' if chars.get(at + 1) == Some(&'*') => {
                if chars.get(at + 2) == Some(&'/') {
                    out.push(Piece::DeepDir);
                    at += 3;
                } else {
                    out.push(Piece::Deep);
                    at += 2;
                }
            }
            '*' => {
                out.push(Piece::Star);
                at += 1;
            }
            '?' => {
                out.push(Piece::One);
                at += 1;
            }
            c => {
                out.push(Piece::Lit(c));
                at += 1;
            }
        }
    }
    out
}

/// Whether `path` matches `pattern`. One row of a table per pattern piece: no recursion, and the
/// work is the pattern length times the path length however many stars there are.
pub(crate) fn glob_match(pattern: &str, path: &str) -> bool {
    let path: Vec<char> = path.chars().collect();
    let n = path.len();
    let mut row = vec![false; n + 1];
    row[0] = true;
    for piece in pieces(pattern) {
        let mut next = vec![false; n + 1];
        match piece {
            Piece::Lit(c) => (0..n).for_each(|j| next[j + 1] = row[j] && path[j] == c),
            Piece::One => (0..n).for_each(|j| next[j + 1] = row[j] && path[j] != '/'),
            Piece::Star | Piece::Deep => {
                for j in 0..=n {
                    next[j] |= row[j];
                    if next[j] && j < n && (piece == Piece::Deep || path[j] != '/') {
                        next[j + 1] = true;
                    }
                }
            }
            Piece::DeepDir => {
                for j in (0..=n).filter(|&j| row[j]) {
                    next[j] = true;
                    for k in j..n {
                        if path[k] == '/' {
                            next[k + 1] = true;
                        }
                    }
                }
            }
        }
        row = next;
    }
    row[n]
}

/// A claim covers a path when the glob matches it, or when the claim names a directory that holds it.
fn claims(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim_end_matches('/');
    glob_match(pattern, path) || glob_match(&format!("{pattern}/**"), path)
}

/// The paths in `git status --porcelain=v1 -z` output. A rename or copy lists both ends.
pub(crate) fn parse_status(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut entries = text.split('\0').filter(|entry| !entry.is_empty());
    let mut paths = Vec::new();
    while let Some(entry) = entries.next() {
        let (Some(status), Some(path)) = (entry.get(..2), entry.get(3..)) else {
            continue;
        };
        paths.push(path.to_owned());
        if status.starts_with(['R', 'C']) {
            paths.extend(entries.next().map(str::to_owned));
        }
    }
    paths
}

fn changed_files(root: &Path) -> Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
        .map_err(|error| anyhow!("could not run git: {error}"))?;
    if !output.status.success() {
        bail!(
            "{} is not a git working tree: {}",
            root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut paths = parse_status(&output.stdout);
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Which nodes claim `path`.
fn owners<'a>(nodes: &'a [Node], path: &str) -> Vec<&'a str> {
    nodes
        .iter()
        .filter(|node| node.owns.iter().any(|pattern| claims(pattern, path)))
        .map(|node| node.name.as_str())
        .collect()
}

pub(crate) fn run(args: AuditArgs) -> Result<i32> {
    let manifest = Manifest::read(&manifest::path_for(&args.run))
        .map_err(|_| anyhow!("no run named {:?} (see `h1 runs`)", args.run))?;
    let mut code = 0;
    let claimed = manifest.nodes.iter().any(|node| !node.owns.is_empty());
    if claimed {
        code = audit_files(&manifest.nodes, &args.root)?;
    } else {
        println!(
            "no harness of run {} declares `owns`: nothing to compare",
            args.run
        );
    }
    if args.accept {
        code = code.max(accept(&manifest.nodes, &args.root, args.timeout));
    }
    Ok(code)
}

fn audit_files(nodes: &[Node], root: &Path) -> Result<i32> {
    let changed = changed_files(root)?;
    let (mut owned, mut shared, mut unowned) = (0, 0, 0);
    for path in &changed {
        match owners(nodes, path).as_slice() {
            [] => {
                unowned += 1;
                println!("UNOWNED  {path}");
            }
            [one] => {
                owned += 1;
                println!("owned    {path}  ({one})");
            }
            several => {
                shared += 1;
                println!("SHARED   {path}  ({})", several.join(", "));
            }
        }
    }
    println!(
        "{} changed: {owned} owned, {shared} claimed by more than one harness, {unowned} owned by none",
        changed.len()
    );
    Ok(i32::from(unowned > 0 || shared > 0))
}

/// Runs every `done_when` in `root`, one at a time, and returns 1 when any fails.
fn accept(nodes: &[Node], root: &Path, limit: Duration) -> i32 {
    let mut code = 0;
    for node in nodes {
        let Some(command) = node.done_when.as_deref() else {
            continue;
        };
        match run_command(command, root, limit) {
            Ok(()) => println!("pass     {}  ({command})", node.name),
            Err(reason) => {
                code = 1;
                println!("FAIL     {}  ({command}): {reason}", node.name);
            }
        }
    }
    code
}

/// Runs `sh -c command`, polling so a hung command is killed at `limit`. Output goes to a file so a
/// chatty command cannot fill a pipe nobody reads; the tail of it explains a failure.
fn run_command(command: &str, root: &Path, limit: Duration) -> Result<(), String> {
    let log = session::session_dir().join(format!("audit-{}.out", std::process::id()));
    fs::create_dir_all(session::session_dir()).map_err(|error| error.to_string())?;
    let file = fs::File::create(&log).map_err(|error| error.to_string())?;
    let mut child = Command::new("sh")
        .args(["-c", command])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(file.try_clone().map_err(|error| error.to_string())?)
        .stderr(file)
        .spawn()
        .map_err(|error| error.to_string())?;
    let begun = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => {
                break Err(format!(
                    "exit {}{}",
                    status
                        .code()
                        .map_or_else(|| "by signal".to_owned(), |c| c.to_string()),
                    tail(&log)
                ));
            }
            Ok(None) if begun.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!(
                    "no end after {}s, killed{}",
                    limit.as_secs(),
                    tail(&log)
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => break Err(error.to_string()),
        }
    };
    let _ = fs::remove_file(&log);
    result
}

/// The last line of a command's output, as ` - text`, or nothing.
fn tail(log: &Path) -> String {
    let Ok(mut file) = fs::File::open(log) else {
        return String::new();
    };
    let length = file.metadata().map_or(0, |meta| meta.len());
    let _ = file.seek(SeekFrom::Start(length.saturating_sub(512)));
    let mut text = String::new();
    let _ = file.read_to_string(&mut text);
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| format!(" - {}", line.trim()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_like_paths() {
        // (pattern, path, matches?)
        let rows = [
            ("src/a.rs", "src/a.rs", true),
            ("src/a.rs", "src/b.rs", false),
            ("src/*.rs", "src/a.rs", true),
            ("src/*.rs", "src/deep/a.rs", false),
            ("src/**", "src/deep/a.rs", true),
            ("src/**", "src", false),
            ("src/**/a.rs", "src/a.rs", true),
            ("src/**/a.rs", "src/x/y/a.rs", true),
            ("src/**/a.rs", "src/x/b.rs", false),
            ("**/a.rs", "a.rs", true),
            ("**/a.rs", "x/y/a.rs", true),
            ("a?c", "abc", true),
            ("a?c", "a/c", false),
            ("*", "a/b", false),
            ("**", "a/b", true),
            ("", "", true),
            ("", "a", false),
            ("**/**/x", "a/b/x", true),
        ];
        for (pattern, path, want) in rows {
            assert_eq!(glob_match(pattern, path), want, "{pattern} vs {path}");
        }
        // a claim on a directory covers what is under it, and only that.
        assert!(claims("crates/h1-reap", "crates/h1-reap/src/lib.rs"));
        assert!(claims("crates/h1-reap/", "crates/h1-reap/Cargo.toml"));
        assert!(!claims("crates/h1-reap", "crates/h1-reap-extra/x"));
        // a hostile pattern costs pattern x path, not exponential time.
        let started = Instant::now();
        assert!(!glob_match(
            &"*a".repeat(40),
            &"a".repeat(200).replace("aaaa", "aaab")
        ));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn status_output_yields_every_changed_path() {
        let rows: [(&[u8], &[&str]); 4] = [
            (
                b" M src/a.rs\0?? new file.txt\0",
                &["src/a.rs", "new file.txt"],
            ),
            (
                b"R  to.rs\0from.rs\0 M other\0",
                &["to.rs", "from.rs", "other"],
            ),
            (b"A  x\0D  y\0", &["x", "y"]),
            (b"", &[]),
        ];
        for (bytes, want) in rows {
            assert_eq!(
                parse_status(bytes),
                want,
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
    }
}
