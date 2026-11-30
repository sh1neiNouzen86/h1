//! Token accounting for h1: what a session has used, read from the harness's own transcript.
//!
//! h1 hosts harnesses in a PTY, so it never sees API traffic. The numbers come from the
//! transcript a harness writes to disk. Claude Code repeats one message's `usage` on every line
//! that carries one of its content blocks, so lines are folded by message id and never summed.
//!
//! Everything here is a plain loop over lines; nothing recurses.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::ops::AddAssign;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// Tokens one message used, split the way the provider reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    /// Tokens written to the prompt cache.
    pub cache_write: u64,
    /// Tokens served from the prompt cache. Reported, never counted against a budget.
    pub cache_read: u64,
}

impl Usage {
    /// What counts against `max_tokens`: fresh work, input + output + cache writes. Cache reads
    /// are the same context re-read every turn, so counting them would exhaust a budget on idle
    /// history instead of on new work.
    pub fn spent(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_write)
    }

    /// Field-wise maximum: a usage record that grows while a message streams keeps its final value.
    fn max(self, other: Usage) -> Usage {
        Usage {
            input: self.input.max(other.input),
            output: self.output.max(other.output),
            cache_write: self.cache_write.max(other.cache_write),
            cache_read: self.cache_read.max(other.cache_read),
        }
    }
}

impl AddAssign for Usage {
    fn add_assign(&mut self, other: Usage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
    }
}

/// One session's usage, one entry per message id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ledger {
    messages: HashMap<String, Usage>,
    /// Lines that were not JSON or had no usable usage record, so a caller can say the count is partial.
    pub skipped: u64,
}

impl Ledger {
    /// Records a message's usage. A repeat of the same id keeps the larger value of each field.
    pub fn absorb(&mut self, id: &str, usage: Usage) {
        let slot = self.messages.entry(id.to_owned()).or_default();
        *slot = slot.max(usage);
    }

    /// Reads one Claude Code transcript line; lines without usage are ignored.
    pub fn absorb_claude_line(&mut self, line: &str) {
        match parse_claude_line(line) {
            Line::Usage(id, usage) => self.absorb(&id, usage),
            Line::Other => {}
            Line::Bad => self.skipped += 1,
        }
    }

    /// Folds another ledger in, keeping the larger value for any message both have seen. A resumed
    /// Claude Code session replays earlier messages, with the same ids, into a new file.
    pub fn merge(&mut self, other: &Ledger) {
        for (id, usage) in &other.messages {
            self.absorb(id, *usage);
        }
        self.skipped += other.skipped;
    }

    /// Everything the session used.
    pub fn total(&self) -> Usage {
        let mut sum = Usage::default();
        for usage in self.messages.values() {
            sum += *usage;
        }
        sum
    }

    /// How many distinct messages were counted.
    pub fn messages(&self) -> usize {
        self.messages.len()
    }
}

/// What one transcript line is.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// An assistant message with an id and a usage record.
    Usage(String, Usage),
    /// Valid JSON that carries no usage (user turns, tool results, summaries).
    Other,
    /// Not JSON, or an assistant message whose usage cannot be read.
    Bad,
}

fn parse_claude_line(line: &str) -> Line {
    let line = line.trim();
    if line.is_empty() {
        return Line::Other;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return Line::Bad;
    };
    let Some(message) = value.get("message").filter(|m| m.is_object()) else {
        return Line::Other;
    };
    let Some(usage) = message.get("usage").filter(|u| u.is_object()) else {
        return Line::Other;
    };
    let Some(id) = message.get("id").and_then(|id| id.as_str()) else {
        return Line::Bad;
    };
    let count = |key: &str| usage.get(key).and_then(|n| n.as_u64());
    let (Some(input), Some(output)) = (count("input_tokens"), count("output_tokens")) else {
        return Line::Bad;
    };
    Line::Usage(
        id.to_owned(),
        Usage {
            input,
            output,
            cache_write: count("cache_creation_input_tokens").unwrap_or(0),
            cache_read: count("cache_read_input_tokens").unwrap_or(0),
        },
    )
}

/// Reads a whole Claude Code transcript (JSON Lines) into a ledger.
pub fn scan_claude_transcript(path: &Path) -> io::Result<Ledger> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut ledger = Ledger::default();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(ledger);
        }
        ledger.absorb_claude_line(&line);
    }
}

/// The directory name Claude Code keeps a working directory's transcripts under: every character
/// that is not an ASCII letter or digit becomes `-`.
pub fn claude_project_dir_name(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Most directory entries looked at when listing transcripts, so a huge history cannot stall a look.
const LIST_CAP: usize = 10_000;

/// Claude Code transcripts that may belong to a session started in `cwd` at `since_ms` (Unix
/// milliseconds): the `*.jsonl` files under `claude_dir/projects/<cwd>` modified since then,
/// sorted by path. `claude_dir` is `$CLAUDE_CONFIG_DIR`, or `~/.claude`.
///
/// This is a guess, not a proof. A file nobody touched since the session began cannot be its own,
/// but another Claude Code session in the same directory looks identical, so callers show the
/// files they counted.
pub fn claude_transcripts(claude_dir: &Path, cwd: &str, since_ms: u64) -> Vec<PathBuf> {
    let dir = claude_dir
        .join("projects")
        .join(claude_project_dir_name(cwd));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let since = UNIX_EPOCH + Duration::from_millis(since_ms);
    let mut found: Vec<PathBuf> = entries
        .take(LIST_CAP)
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .filter(|path| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .is_ok_and(|modified| modified >= since)
        })
        .collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn u(input: u64, output: u64, cache_write: u64, cache_read: u64) -> Usage {
        Usage {
            input,
            output,
            cache_write,
            cache_read,
        }
    }

    #[test]
    fn claude_lines_are_classified() {
        let assistant = |id: &str, usage: &str| {
            format!(r#"{{"type":"assistant","message":{{"id":"{id}","usage":{usage}}}}}"#)
        };
        // (line, expected)
        let rows: Vec<(String, Line)> = vec![
            (
                assistant(
                    "m1",
                    r#"{"input_tokens":2,"output_tokens":880,"cache_creation_input_tokens":16312,"cache_read_input_tokens":29322}"#,
                ),
                Line::Usage("m1".into(), u(2, 880, 16312, 29322)),
            ),
            (
                assistant("m2", r#"{"input_tokens":5,"output_tokens":7}"#),
                Line::Usage("m2".into(), u(5, 7, 0, 0)),
            ),
            (
                r#"{"type":"user","message":{"role":"user","content":"hi"}}"#.into(),
                Line::Other,
            ),
            (r#"{"type":"summary","summary":"x"}"#.into(), Line::Other),
            ("".into(), Line::Other),
            ("not json".into(), Line::Bad),
            (
                assistant("m3", r#"{"input_tokens":"many","output_tokens":1}"#),
                Line::Bad,
            ),
            (
                r#"{"message":{"usage":{"input_tokens":1,"output_tokens":1}}}"#.into(),
                Line::Bad,
            ),
        ];
        for (line, want) in rows {
            assert_eq!(parse_claude_line(&line), want, "{line}");
        }
    }

    #[test]
    fn a_message_repeated_per_content_block_counts_once() {
        let mut ledger = Ledger::default();
        let line = r#"{"message":{"id":"m1","usage":{"input_tokens":2,"output_tokens":880,"cache_creation_input_tokens":10}}}"#;
        for _ in 0..3 {
            ledger.absorb_claude_line(line);
        }
        assert_eq!(ledger.messages(), 1);
        assert_eq!(ledger.total(), u(2, 880, 10, 0));
    }

    #[test]
    fn growing_usage_keeps_the_final_value_and_distinct_messages_add() {
        let mut ledger = Ledger::default();
        ledger.absorb("m1", u(10, 1, 0, 5));
        ledger.absorb("m1", u(10, 40, 0, 5));
        ledger.absorb("m1", u(10, 20, 0, 5));
        ledger.absorb("m2", u(1, 2, 3, 4));
        assert_eq!(ledger.total(), u(11, 42, 3, 9));
        ledger.absorb_claude_line("garbage");
        ledger.absorb_claude_line("");
        assert_eq!(
            ledger.skipped, 1,
            "only the unreadable line is counted as skipped"
        );
    }

    #[test]
    fn merging_ledgers_counts_a_replayed_message_once() {
        let mut first = Ledger::default();
        first.absorb("m1", u(1, 10, 0, 0));
        first.absorb("m2", u(2, 20, 0, 0));
        first.skipped = 1;
        let mut resumed = Ledger::default();
        resumed.absorb("m2", u(2, 20, 0, 0));
        resumed.absorb("m3", u(3, 30, 0, 0));
        let mut all = Ledger::default();
        all.merge(&first);
        all.merge(&resumed);
        assert_eq!(
            (all.messages(), all.total().spent(), all.skipped),
            (3, 66, 1)
        );
    }

    #[test]
    fn spent_leaves_out_cache_reads_and_saturates() {
        assert_eq!(u(2, 880, 16312, 29322).spent(), 17194);
        assert_eq!(u(u64::MAX, 1, 1, 0).spent(), u64::MAX);
        let mut sum = u(u64::MAX, 0, 0, 0);
        sum += u(1, 0, 0, 0);
        assert_eq!(sum.input, u64::MAX);
    }

    #[test]
    fn project_dir_name_matches_claude_code() {
        let rows = [
            ("/home/shin/Work", "-home-shin-Work"),
            ("/home/shin/Projects/h1", "-home-shin-Projects-h1"),
            ("/tmp/a.b_c d", "-tmp-a-b-c-d"),
        ];
        for (cwd, want) in rows {
            assert_eq!(claude_project_dir_name(cwd), want, "{cwd}");
        }
    }

    #[test]
    fn scanning_a_missing_file_is_an_error_and_a_file_is_read_line_by_line() {
        let dir = std::env::temp_dir().join(format!("h1-tokens-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(scan_claude_transcript(&dir.join("nope.jsonl")).is_err());
        let file = dir.join("t.jsonl");
        std::fs::write(
            &file,
            "{\"message\":{\"id\":\"a\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}}\nbroken\n{\"message\":{\"id\":\"b\",\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}}",
        )
        .unwrap();
        let ledger = scan_claude_transcript(&file).unwrap();
        assert_eq!((ledger.total().spent(), ledger.skipped), (10, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transcripts_are_the_jsonl_files_for_that_cwd_touched_since_the_start() {
        let home = std::env::temp_dir().join(format!("h1-tokens-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join(".claude/projects/-work-x");
        let other = home.join(".claude/projects/-work-y");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let touch = |path: PathBuf, secs: u64| {
            let file = std::fs::File::create(&path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        };
        touch(dir.join("old.jsonl"), 100);
        touch(dir.join("new.jsonl"), 2_000);
        touch(dir.join("also-new.jsonl"), 3_000);
        touch(dir.join("notes.txt"), 3_000);
        touch(other.join("elsewhere.jsonl"), 3_000);
        // (cwd, since in ms, expected file names)
        let rows: [(&str, u64, &[&str]); 4] = [
            ("/work/x", 1_000_000, &["also-new.jsonl", "new.jsonl"]),
            ("/work/x", 2_500_000, &["also-new.jsonl"]),
            ("/work/x", 9_000_000, &[]),
            ("/work/none", 0, &[]),
        ];
        for (cwd, since, want) in rows {
            let names: Vec<String> = claude_transcripts(&home.join(".claude"), cwd, since)
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            assert_eq!(names, want, "{cwd} since {since}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
