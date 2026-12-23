//! What H1 keeps for agents, so that none of them has to: the shared
//! instructions every bare agent is handed, and the notes that let one agent
//! carry on where another stopped.

use std::io::Read;
use std::path::{Path, PathBuf};

/// The most instruction text a brief carries, in bytes.
const INSTRUCTIONS: usize = 8000;
/// The most note text kept for one job, and for one note, in bytes.
const NOTES: usize = 4000;
const NOTE: usize = 600;

fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The project's instruction files, from the repository root down to `cwd`.
/// A link that leads out of the project is not followed.
fn project_files(cwd: &Path) -> Vec<PathBuf> {
    let top = cwd
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd);
    let Ok(real_top) = top.canonicalize() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(top))
        .filter_map(|dir| {
            ["AGENTS.md", "CLAUDE.md"]
                .iter()
                .map(|name| dir.join(name))
                .find(|file| {
                    file.canonicalize()
                        .is_ok_and(|real| real.starts_with(&real_top) && real.is_file())
                })
        })
        .collect();
    files.reverse();
    files
}

/// `<home>/AGENTS.md`, yours for every agent, then the project's own.
pub fn instructions(home: &Path, cwd: &Path) -> String {
    let mut files = vec![home.join("AGENTS.md")];
    files.extend(project_files(cwd));
    let mut out = String::new();
    for file in files {
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&file)
            .and_then(|f| f.take(INSTRUCTIONS as u64 + 1).read_to_end(&mut bytes));
        if read.is_err() || bytes.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let left = INSTRUCTIONS.saturating_sub(out.len());
        let part = cut(&text, left);
        out.push_str(&format!(
            "\n\nInstructions from {}:\n{part}",
            file.display()
        ));
        if part.len() < text.len() {
            out.push_str("\n(cut short: read the file for the rest)");
        }
    }
    out
}

/// The notes of one job. They outlive the agent, the house and the daemon.
pub struct Notes(PathBuf);

impl Notes {
    /// `job` tells two jobs apart that run under the same unit name.
    pub fn of(state_dir: &Path, unit: &str, job: &str) -> Notes {
        let id = crate::scope::fnv(job.as_bytes());
        Notes(state_dir.join("notes").join(format!("{unit}-{id:016x}.md")))
    }

    pub fn read(&self) -> String {
        std::fs::read_to_string(&self.0).unwrap_or_default()
    }

    /// Add one line. The oldest lines go when the whole grows too long.
    pub fn add(&self, text: &str) -> Result<(), String> {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut all = self.read();
        all.push_str(&format!("- {}\n", cut(&line, NOTE)));
        while all.len() > NOTES {
            match all.split_once('\n') {
                Some((_, rest)) => all = rest.to_owned(),
                None => break,
            }
        }
        let fail = |e: std::io::Error| format!("{}: {e}", self.0.display());
        if let Some(dir) = self.0.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let temp = self.0.with_extension("tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .open(&temp)
            .and_then(|mut f| std::io::Write::write_all(&mut f, all.as_bytes()))
            .and_then(|()| std::fs::rename(&temp, &self.0))
            .map_err(fail)
    }

    /// The job is done: keep the notes aside, so a later run starts clean.
    pub fn close(&self) {
        let _ = std::fs::rename(&self.0, self.0.with_extension("done.md"));
    }
}
