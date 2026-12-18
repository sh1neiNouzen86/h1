//! `h1 tokens`, and the token gate `h1 guard` uses: what sessions have used, read from the
//! harness's own transcripts.
//!
//! h1 hosts a harness in a PTY and never sees its API traffic, so the only record of usage is the
//! transcript the harness writes. Only Claude Code's is read so far. A session of any other
//! program is listed as unread, never counted as zero.
//!
//! Which transcript belongs to which session is a guess: files in the session's directory that
//! changed since it started. Two Claude Code sessions in one directory look the same, so the
//! files that were counted are always printed.

use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
};

use anyhow::{Result, anyhow};
use clap::Args;
use h1_tokens::{Ledger, Usage};
use serde_json::{Value, json};

use crate::{battleplan::manifest, lifecycle, session};

#[derive(Debug, Args)]
pub(crate) struct TokensArgs {
    /// Only the sessions of this run. Counts everything written since the run was created, so
    /// sessions that have already stopped still count. Shows the run's `max_tokens`.
    #[arg(long, value_name = "RUN", conflicts_with_all = ["names", "all"])]
    run: Option<String>,
    /// Only this session. Repeatable.
    #[arg(long = "name", short = 'n', value_name = "NAME")]
    names: Vec<String>,
    /// Every registered session.
    #[arg(long)]
    all: bool,
    /// Print JSON instead of a table.
    #[arg(long)]
    json: bool,
}

/// One transcript that was read.
pub(crate) struct FileSpend {
    path: PathBuf,
    ledger: Ledger,
    /// Sessions whose directory and start time make this file theirs. More than one means the
    /// numbers cannot be split between them.
    sessions: Vec<String>,
}

/// What a set of sessions has used.
pub(crate) struct Spend {
    files: Vec<FileSpend>,
    /// Every file merged, a message counted once even when a resumed session replayed it.
    all: Ledger,
    /// Sessions nothing could be read for, as `name (program)`.
    unread: Vec<String>,
    /// Transcripts that were found and could not be opened.
    unreadable: usize,
}

impl Spend {
    /// What counts against a limit.
    pub(crate) fn spent(&self) -> u64 {
        self.all.total().spent()
    }
}

/// The program a session hosts: the first word of its command, without directory or `.exe`.
fn program(entry: &session::Entry) -> String {
    let first = entry.command.first().map(String::as_str).unwrap_or("");
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first);
    name.strip_suffix(".exe").unwrap_or(name).to_owned()
}

/// Claude Code's own directory: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub(crate) fn claude_dir() -> Result<PathBuf> {
    let set = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
    set("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".claude")))
        .ok_or_else(|| {
            anyhow!("cannot find Claude Code's directory: set CLAUDE_CONFIG_DIR or HOME")
        })
}

/// Reads what `entries` have used. `floor_ms` replaces each session's own start time as the
/// moment from which files count (a run uses its creation time, so stopped sessions still count).
pub(crate) fn measure(
    entries: &[session::Entry],
    floor_ms: Option<u64>,
    claude_dir: &Path,
) -> Spend {
    let mut owners: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    let mut unread = Vec::new();
    for entry in entries {
        let which = program(entry);
        match (which.as_str(), entry.cwd.as_deref()) {
            ("claude", Some(cwd)) => {
                let since = floor_ms.unwrap_or(entry.started_ms);
                for path in h1_tokens::claude_transcripts(claude_dir, cwd, since) {
                    owners.entry(path).or_default().push(entry.name.clone());
                }
            }
            ("claude", None) => {
                unread.push(format!("{} (claude, no directory recorded)", entry.name))
            }
            _ => unread.push(format!("{} ({which})", entry.name)),
        }
    }
    let mut files = Vec::new();
    let mut all = Ledger::default();
    let mut unreadable = 0;
    for (path, sessions) in owners {
        match h1_tokens::scan_claude_transcript(&path) {
            Ok(ledger) => {
                all.merge(&ledger);
                files.push(FileSpend {
                    path,
                    ledger,
                    sessions,
                });
            }
            Err(_) => unreadable += 1,
        }
    }
    Spend {
        files,
        all,
        unread,
        unreadable,
    }
}

/// A token limit to hold a run to, and where counting starts.
pub(crate) struct Gate {
    pub limit: u64,
    pub floor_ms: Option<u64>,
    pub claude_dir: PathBuf,
}

/// The gate for `h1 guard`: `--max-tokens`, else the run's own limit from its manifest. `None`
/// when neither is set.
pub(crate) fn gate_for(run: Option<&str>, flag: Option<u64>) -> Result<Option<Gate>> {
    let recorded = match run {
        Some(run) => Some(
            manifest::Manifest::read(&manifest::path_for(run))
                .map_err(|_| anyhow!("no run named {run:?} (see `h1 runs`)"))?,
        ),
        None => None,
    };
    let limit = flag.or(recorded.as_ref().and_then(|m| m.max_tokens));
    let Some(limit) = limit else {
        return Ok(None);
    };
    Ok(Some(Gate {
        limit,
        floor_ms: recorded.map(|m| m.created_ms),
        claude_dir: claude_dir()?,
    }))
}

pub(crate) fn run(args: TokensArgs) -> Result<i32> {
    if args.run.is_none() && args.names.is_empty() && !args.all {
        return Err(anyhow!(
            "say which sessions: --run RUN, -n NAME (repeatable) or --all"
        ));
    }
    let entries = lifecycle::entries_in_scope(args.run.as_deref(), &args.names, args.all)?;
    let recorded = match &args.run {
        Some(run) => Some(
            manifest::Manifest::read(&manifest::path_for(run))
                .map_err(|_| anyhow!("no run named {run:?} (see `h1 runs`)"))?,
        ),
        None => None,
    };
    let spend = measure(
        &entries,
        recorded.as_ref().map(|m| m.created_ms),
        &claude_dir()?,
    );
    let limit = recorded.and_then(|m| m.max_tokens);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&to_json(&spend, limit))?);
    } else {
        print!("{}", table(&spend, limit));
    }
    Ok(0)
}

fn usage_json(usage: Usage) -> Value {
    json!({
        "input": usage.input,
        "output": usage.output,
        "cache_write": usage.cache_write,
        "cache_read": usage.cache_read,
        "spent": usage.spent(),
    })
}

fn to_json(spend: &Spend, limit: Option<u64>) -> Value {
    json!({
        "total": usage_json(spend.all.total()),
        "messages": spend.all.messages(),
        "skipped_lines": spend.all.skipped,
        "limit": limit,
        "files": spend.files.iter().map(|f| json!({
            "path": f.path.display().to_string(),
            "messages": f.ledger.messages(),
            "usage": usage_json(f.ledger.total()),
            "sessions": f.sessions,
        })).collect::<Vec<_>>(),
        "unread_sessions": spend.unread,
        "unreadable_files": spend.unreadable,
    })
}

fn table(spend: &Spend, limit: Option<u64>) -> String {
    let mut out = String::new();
    out.push_str(
        "tokens from Claude Code transcripts; cache reads are shown but not counted as spent\n",
    );
    out.push_str(&format!(
        "{:>7} {:>10} {:>9} {:>9} {:>10} {:>12}  {}\n",
        "MSGS", "SPENT", "INPUT", "OUTPUT", "CACHE-W", "CACHE-R", "TRANSCRIPT (sessions)"
    ));
    let row = |messages: usize, usage: Usage, label: &str| {
        format!(
            "{messages:>7} {:>10} {:>9} {:>9} {:>10} {:>12}  {label}\n",
            usage.spent(),
            usage.input,
            usage.output,
            usage.cache_write,
            usage.cache_read
        )
    };
    for file in &spend.files {
        let label = format!("{} ({})", file.path.display(), file.sessions.join(", "));
        out.push_str(&row(file.ledger.messages(), file.ledger.total(), &label));
    }
    out.push_str(&row(spend.all.messages(), spend.all.total(), "total"));
    if let Some(limit) = limit {
        let used = spend.spent();
        out.push_str(&format!(
            "limit {limit}: {used} spent ({}%)\n",
            used.saturating_mul(100) / limit.max(1)
        ));
    }
    if spend.files.iter().any(|f| f.sessions.len() > 1) {
        out.push_str(
            "note: a transcript listed with several sessions cannot be split between them\n",
        );
    }
    if !spend.unread.is_empty() {
        out.push_str(&format!(
            "not counted, no reader for the program: {}\n",
            spend.unread.join(", ")
        ));
    }
    if spend.all.skipped > 0 {
        out.push_str(&format!(
            "{} transcript lines could not be read; the total is a lower bound\n",
            spend.all.skipped
        ));
    }
    if spend.unreadable > 0 {
        out.push_str(&format!(
            "{} transcript files could not be opened; the total is a lower bound\n",
            spend.unreadable
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, command: &[&str], cwd: Option<&str>, started_ms: u64) -> session::Entry {
        session::Entry {
            name: name.to_owned(),
            pid: 1,
            socket: String::new(),
            command: command.iter().map(|word| (*word).to_owned()).collect(),
            cwd: cwd.map(str::to_owned),
            title: None,
            cols: 80,
            rows: 24,
            started_ms,
            role: None,
            parent: None,
            model: None,
            brief: None,
            resume_log: None,
            new_cmd: None,
            ready_regex: None,
            auto_rearm: false,
            env_names: Vec::new(),
            child_pid: None,
            daemon: false,
        }
    }

    fn line(id: &str, output: u64) -> String {
        format!(
            "{{\"message\":{{\"id\":\"{id}\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":{output}}}}}}}\n"
        )
    }

    #[test]
    fn measure_reads_claude_sessions_once_and_names_the_ones_it_cannot_read() {
        let base = env::temp_dir().join(format!("h1-tokens-measure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("projects").join("-work-x");
        std::fs::create_dir_all(&dir).unwrap();
        // two files, one message (m2) replayed into both by a resume.
        std::fs::write(dir.join("a.jsonl"), line("m1", 10) + &line("m2", 20)).unwrap();
        std::fs::write(dir.join("b.jsonl"), line("m2", 20) + &line("m3", 30)).unwrap();
        let entries = [
            entry(
                "one",
                &["/usr/bin/claude", "--model", "x"],
                Some("/work/x"),
                0,
            ),
            entry("two", &["claude"], Some("/work/x"), 0),
            entry("pi-1", &["pi"], Some("/work/x"), 0),
            entry("lost", &["claude.exe"], None, 0),
        ];
        let spend = measure(&entries, None, &base);
        // m1 + m2 + m3: (1+10) + (1+20) + (1+30), m2 once.
        assert_eq!((spend.all.messages(), spend.spent()), (3, 63));
        assert_eq!(spend.files.len(), 2);
        assert!(spend.files.iter().all(|f| f.sessions == ["one", "two"]));
        assert_eq!(
            spend.unread,
            ["pi-1 (pi)", "lost (claude, no directory recorded)"]
        );
        let shown = table(&spend, Some(126));
        for want in [
            "limit 126: 63 spent (50%)",
            "cannot be split between them",
            "no reader for the program: pi-1 (pi)",
        ] {
            assert!(shown.contains(want), "{want:?} missing from:\n{shown}");
        }
        // a start time after every file's modification time leaves nothing to count.
        let later = measure(&entries[..1], Some(u64::MAX / 4_000_000), &base);
        assert_eq!(later.spent(), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_program_is_the_first_word_without_directory_or_exe() {
        let rows: [(&[&str], &str); 5] = [
            (&["claude"], "claude"),
            (&["/usr/local/bin/claude", "-p"], "claude"),
            (&["C:\\bin\\claude.exe"], "claude"),
            (&["pi", "--provider", "muse"], "pi"),
            (&[], ""),
        ];
        for (command, want) in rows {
            assert_eq!(program(&entry("n", command, None, 0)), want, "{command:?}");
        }
    }
}
