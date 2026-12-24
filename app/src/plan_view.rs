//! The plan file itself, read-only: find the newest `.bp` file in the scope
//! folder, read it, and turn its lines into styled runs. Drawing is in
//! main.rs; nothing here ever writes to the file.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Normal,
    /// A `//` or `#` comment, dimmed but readable.
    Comment,
    /// A block header line: env, variable, house, production, observer.
    Header,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub runs: Vec<Run>,
}

impl Line {
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }

    /// Columns the line takes in a monospace face (one per character, so
    /// box drawing in comments keeps its alignment).
    pub fn cols(&self) -> usize {
        self.runs.iter().map(|r| r.text.chars().count()).sum()
    }
}

#[derive(Debug, Clone)]
pub struct PlanFile {
    pub path: PathBuf,
    pub name: String,
    pub lines: Vec<Line>,
    /// Widest line, in columns.
    pub cols: usize,
    stamp: (SystemTime, u64),
}

impl PlanFile {
    /// Columns for the line numbers and the space after them.
    pub fn gutter(&self) -> usize {
        self.lines.len().max(1).to_string().len() + 2
    }

    pub fn display_cols(&self) -> usize {
        self.gutter() + self.cols
    }

    /// The file as it is now: `current` kept while it is unchanged, reread
    /// when it changes, the newest `.bp` when one appears, and none when
    /// the scope folder holds no `.bp` file. A file caught mid-write keeps
    /// the last good reading until the next look.
    pub fn refresh(scope: &Path, current: Option<PlanFile>) -> Option<PlanFile> {
        let path = find(scope)?;
        if let Some(cur) = &current
            && cur.path == path
            && stamp_of(&path) == Some(cur.stamp)
        {
            return current;
        }
        match load(path.clone()) {
            Some(file) => Some(file),
            None => current.filter(|cur| cur.path == path),
        }
    }
}

fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The newest `.bp` file in `scope` (not below it), if there is one.
pub fn find(scope: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(scope).ok()?;
    newest(entries.filter_map(|entry| {
        let path = entry.ok()?.path();
        if path.extension().is_none_or(|ext| ext != "bp") {
            return None;
        }
        // metadata follows links: a symlinked plan file counts, a folder
        // named like one does not.
        let meta = fs::metadata(&path).ok()?;
        meta.is_file().then_some((path, meta.modified().ok()?))
    }))
}

fn newest(candidates: impl Iterator<Item = (PathBuf, SystemTime)>) -> Option<PathBuf> {
    candidates
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
        .map(|(path, _)| path)
}

fn load(path: PathBuf) -> Option<PlanFile> {
    // Stamp before reading, so a change during the read is seen next time.
    let stamp = stamp_of(&path)?;
    let text = fs::read_to_string(&path).ok()?;
    let lines = styled_lines(&text);
    let cols = lines.iter().map(Line::cols).max().unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(PlanFile {
        path,
        name,
        lines,
        cols,
        stamp,
    })
}

/// Every line of `text`, alignment kept, split into styled runs that join
/// back into the line (tabs widened to the next multiple of eight).
pub fn styled_lines(text: &str) -> Vec<Line> {
    let mut quote = None;
    text.lines()
        .map(|line| styled_line(line, &mut quote))
        .collect()
}

fn styled_line(raw: &str, quote: &mut Option<char>) -> Line {
    let line = expand_tabs(raw);
    let starts_in_string = quote.is_some();
    let runs = match comment_at(&line, quote) {
        Some(at) if line[..at].trim().is_empty() => vec![Run {
            text: line,
            style: Style::Comment,
        }],
        Some(at) => vec![
            Run {
                style: if starts_in_string {
                    Style::Normal
                } else {
                    code_style(&line[..at])
                },
                text: line[..at].to_owned(),
            },
            Run {
                text: line[at..].to_owned(),
                style: Style::Comment,
            },
        ],
        None if line.is_empty() => Vec::new(),
        None => vec![Run {
            style: if starts_in_string {
                Style::Normal
            } else {
                code_style(&line)
            },
            text: line,
        }],
    };
    Line { runs }
}

fn code_style(code: &str) -> Style {
    if is_header(code) {
        Style::Header
    } else {
        Style::Normal
    }
}

fn is_header(code: &str) -> bool {
    let trimmed = code.trim_start();
    let end = trimmed
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(trimmed.len());
    let (word, rest) = trimmed.split_at(end);
    matches!(
        word,
        "env" | "variable" | "house" | "production" | "observer"
    ) && !rest.trim_start().starts_with('=')
}

/// Where a comment starts in `line`, if it has one. Comment marks inside a
/// quoted string are the string's, not a comment. bp strings may span
/// lines, so `quote` carries the open quote, if any, from line to line:
/// double-quoted strings take backslash escapes, backtick strings are raw.
fn comment_at(line: &str, quote: &mut Option<char>) -> Option<usize> {
    let mut escaped = false;
    let mut chars = line.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match *quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if q == '"' && c == '\\' {
                    escaped = true;
                } else if c == q {
                    *quote = None;
                }
            }
            None => match c {
                '"' | '`' => *quote = Some(c),
                '#' => return Some(at),
                '/' if chars.peek().is_some_and(|&(_, next)| next == '/') => {
                    return Some(at);
                }
                _ => {}
            },
        }
    }
    None
}

fn expand_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len());
    let mut col = 0;
    for c in line.chars() {
        if c == '\t' {
            let spaces = 8 - col % 8;
            out.extend(std::iter::repeat_n(' ', spaces));
            col += spaces;
        } else {
            out.push(c);
            col += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn styles(line: &Line) -> Vec<Style> {
        line.runs.iter().map(|r| r.style).collect()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("h1-plan-view-{}-{tag}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn headers_comments_and_strings() {
        let text = [
            "battleplan 1",
            "// objective ─► COMMAND CENTER",
            "production \"barracks\" { # spawn one",
            "  units = 1 # one first",
            "  brief = \"a # b // c\"",
            "  house = \"muse\"",
            "variable \"objective\" {}",
            "env {",
            "observer {",
        ]
        .join("\n");
        let lines = styled_lines(&text);
        assert_eq!(lines.len(), 9);
        for (line, raw) in lines.iter().zip(text.lines()) {
            assert_eq!(line.text(), raw);
        }
        assert_eq!(styles(&lines[0]), [Style::Normal]);
        assert_eq!(styles(&lines[1]), [Style::Comment]);
        assert_eq!(styles(&lines[2]), [Style::Header, Style::Comment]);
        assert_eq!(styles(&lines[3]), [Style::Normal, Style::Comment]);
        assert_eq!(styles(&lines[4]), [Style::Normal]);
        assert_eq!(styles(&lines[5]), [Style::Normal]);
        assert_eq!(styles(&lines[6]), [Style::Header]);
        assert_eq!(styles(&lines[7]), [Style::Header]);
        assert_eq!(styles(&lines[8]), [Style::Header]);
        assert!(styled_lines("\n")[0].runs.is_empty());
    }

    #[test]
    fn comment_marks_inside_strings() {
        let text = [
            "  raw = `a # b // c` # tail",
            "  raw_close = `a\\` # tail",
            r#"  esc = "a \" # b" # tail"#,
            r#"  esc_close = "a\\" # tail"#,
            "  brief = `first",
            "  # still the string // too",
            "  last` # tail",
            "  note = \"first",
            "  // still the string # too",
            "  last\" # tail",
            "# a real comment",
        ]
        .join("\n");
        let lines = styled_lines(&text);
        for line in &lines[..4] {
            assert_eq!(styles(line), [Style::Normal, Style::Comment]);
        }
        assert_eq!(styles(&lines[4]), [Style::Normal]);
        assert_eq!(styles(&lines[5]), [Style::Normal]);
        assert_eq!(styles(&lines[6]), [Style::Normal, Style::Comment]);
        assert_eq!(styles(&lines[7]), [Style::Normal]);
        assert_eq!(styles(&lines[8]), [Style::Normal]);
        assert_eq!(styles(&lines[9]), [Style::Normal, Style::Comment]);
        assert_eq!(styles(&lines[10]), [Style::Comment]);
    }

    #[test]
    fn alignment_is_kept() {
        let lines = styled_lines("  a   b\n\tx\n// ┌──┐");
        assert_eq!(lines[0].text(), "  a   b");
        assert_eq!(lines[1].text(), "        x");
        assert_eq!(lines[2].cols(), 7);
    }

    #[test]
    fn newest_bp_file_wins() {
        let dir = temp_dir("newest");
        fs::write(dir.join("old.bp"), "battleplan 1\n").unwrap();
        std::thread::sleep(Duration::from_millis(10));
        fs::write(dir.join("new.bp"), "battleplan 1\n").unwrap();
        fs::write(dir.join("notes.txt"), "newer, but not a plan\n").unwrap();
        fs::create_dir(dir.join("folder.bp")).unwrap();
        assert_eq!(find(&dir), Some(dir.join("new.bp")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refresh_rereads_changes_and_vanishes() {
        let dir = temp_dir("refresh");
        assert!(PlanFile::refresh(&dir, None).is_none());
        let path = dir.join("plan.bp");
        fs::write(&path, "battleplan 1\n").unwrap();
        let first = PlanFile::refresh(&dir, None).unwrap();
        assert_eq!(first.name, "plan.bp");
        assert_eq!(first.lines.len(), 1);
        assert_eq!(first.gutter(), 3);
        fs::write(&path, "battleplan 1\n// changed\n").unwrap();
        let second = PlanFile::refresh(&dir, Some(first)).unwrap();
        assert_eq!(second.lines.len(), 2);
        assert_eq!(second.lines[1].text(), "// changed");
        fs::remove_file(&path).unwrap();
        assert!(PlanFile::refresh(&dir, Some(second)).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
