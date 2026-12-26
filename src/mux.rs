//! Layer 2: the terminal multiplexer. Every hosted process gets a PTY this
//! owns, and a libghostty-vt terminal that holds its screen.
//!
//! The mux lives on one thread. Reader and waiter threads only send messages
//! to the owner, which hands them back through [`Mux::handle`].

use crate::env::Vars;
use libghostty_vt::{RenderState, Terminal, TerminalOptions, render};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

const SCROLLBACK_BYTES: usize = 200_000;
const DEAD_PANES_KEPT: usize = 60;
const LOOK_EVERY: Duration = Duration::from_millis(200);
const KILL_GRACE: Duration = Duration::from_secs(3);

pub enum MuxMsg {
    Output(u64, Vec<u8>),
    Exit(u64, i32),
}

pub type Sink = Arc<dyn Fn(MuxMsg) + Send + Sync>;

/// Where a pane sits in a battle plan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Tag {
    /// `service`, `agent` or `shell`.
    pub kind: String,
    pub production: String,
    pub index: usize,
    pub generation: u32,
    pub house: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnSpec {
    pub name: String,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// The whole environment of the child.
    pub env: Vars,
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub tag: Tag,
}

pub use crate::bus::Event;

/// A run of cells that share a style.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Run {
    pub t: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
}

pub struct Pane {
    pub id: u64,
    pub name: String,
    pub argv: Vec<String>,
    pub tag: Tag,
    pub cols: u16,
    pub rows: u16,
    pub pid: Option<u32>,
    pub exit: Option<i32>,
    /// Why it was killed, or what became of it.
    pub note: String,
    /// Bumped on every screen change.
    pub rev: u64,
    pub started: Instant,
    last_change: Instant,
    screen_hash: u64,
    kill_at: Option<Instant>,
    /// Descendants last seen under this pane: (pid, start time). A child
    /// that setsid or takes its own process group escapes the group signal,
    /// so the tree is remembered while the leader still names it.
    tree: Vec<(u32, u64)>,
    /// Output has arrived since the screen was last compared.
    fresh: bool,
    looked: Instant,
    terminal: Terminal<'static, 'static>,
    render: RenderState<'static>,
    replies: Rc<RefCell<Vec<u8>>>,
    /// Typed input to the process; `None` for a pane H1 feeds itself.
    input: Option<Sender<Vec<u8>>>,
    master: Option<Box<dyn MasterPty + Send>>,
}

impl Pane {
    pub fn alive(&self) -> bool {
        self.exit.is_none()
    }

    /// Asked to end, but not finished yet.
    pub fn asked_to_end(&self) -> bool {
        self.kill_at.is_some() && self.alive()
    }

    /// Note whether the screen says anything new.
    fn look(&mut self) {
        self.fresh = false;
        self.looked = Instant::now();
        let scrolled = self.terminal.scrollback_rows().unwrap_or(0);
        let hash = progress(&self.text(), scrolled);
        if hash != self.screen_hash {
            self.screen_hash = hash;
            self.last_change = self.looked;
        }
    }

    /// How long the screen has not changed.
    pub fn quiet(&self) -> Duration {
        self.last_change.elapsed()
    }

    /// The visible screen, one list of styled runs per row.
    pub fn styled(&mut self) -> Vec<Vec<Run>> {
        self.try_styled().unwrap_or_default()
    }

    fn try_styled(&mut self) -> libghostty_vt::error::Result<Vec<Vec<Run>>> {
        let snapshot = self.render.update(&self.terminal)?;
        let mut rows = render::RowIterator::new()?;
        let mut cells = render::CellIterator::new()?;
        let mut row_iter = rows.update(&snapshot)?;
        let mut out = Vec::new();
        let hex = |c: libghostty_vt::style::RgbColor| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
        let mut text = String::new();
        while let Some(row) = row_iter.next() {
            let mut runs: Vec<Run> = Vec::new();
            let mut cell_iter = cells.update(row)?;
            while let Some(cell) = cell_iter.next() {
                text.clear();
                if cell.graphemes_len()? > 0 {
                    cell.graphemes_utf8(&mut text)?;
                } else {
                    text.push(' ');
                }
                let mut f = cell.fg_color()?.map(hex);
                let mut b = cell.bg_color()?.map(hex);
                let mut bold = false;
                if cell.has_styling()? {
                    let style = cell.style()?;
                    bold = style.bold;
                    if style.inverse {
                        let (nf, nb) = (
                            b.take().unwrap_or_else(|| "#101014".into()),
                            f.take().unwrap_or_else(|| "#d0d0d0".into()),
                        );
                        f = Some(nf);
                        b = Some(nb);
                    }
                }
                match runs.last_mut() {
                    Some(r) if r.f == f && r.b == b && r.bold == bold => r.t.push_str(&text),
                    _ => runs.push(Run {
                        t: text.clone(),
                        f,
                        b,
                        bold,
                    }),
                }
            }
            if let Some(last) = runs.last_mut()
                && last.b.is_none()
            {
                last.t.truncate(last.t.trim_end().len());
            }
            out.push(runs);
        }
        Ok(out)
    }

    /// The screen as it may be shown to anyone: secret values masked.
    pub fn shown(&mut self, secrets: &[String]) -> Vec<Vec<Run>> {
        let mut rows = self.styled();
        crate::screen_mask::mask(&mut rows, secrets);
        rows
    }

    /// The visible screen as plain text, without trailing blank lines. As it
    /// is, for H1's own reading; use [`Pane::shown_text`] to send it out.
    pub fn text(&mut self) -> String {
        Self::plain(&self.styled())
    }

    /// [`Pane::text`] with secret values masked.
    pub fn shown_text(&mut self, secrets: &[String]) -> String {
        Self::plain(&self.shown(secrets))
    }

    fn plain(rows: &[Vec<Run>]) -> String {
        let mut lines: Vec<String> = rows
            .iter()
            .map(|row| {
                let line: String = row.iter().map(|r| r.t.as_str()).collect();
                line.trim_end().to_owned()
            })
            .collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }
}

pub struct Mux {
    pub panes: Vec<Pane>,
    pub bus: Arc<crate::bus::Bus>,
    next_id: u64,
    sink: Sink,
    tree_looked: Option<Instant>,
}

/// A fingerprint of what a screen says. Spinners and running clocks are left
/// out, so a program that only waits does not look busy.
fn progress(screen: &str, scrolled: usize) -> u64 {
    screen
        .chars()
        .filter(|c| !c.is_ascii_digit() && !('\u{2800}'..='\u{28ff}').contains(c))
        .map(u32::from)
        .chain([scrolled as u32])
        .fold(0xcbf29ce484222325u64, |h, c| {
            (h ^ u64::from(c)).wrapping_mul(0x100000001b3)
        })
}

/// Signal a child and everything in its session.
pub fn signal(pid: u32, hard: bool) {
    #[cfg(unix)]
    unsafe {
        let group = pid as libc::pid_t;
        if hard {
            libc::killpg(group, libc::SIGKILL);
        } else {
            // Interactive shells ignore TERM but not HUP.
            libc::killpg(group, libc::SIGTERM);
            libc::killpg(group, libc::SIGHUP);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = hard;
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .status();
    }
}

/// Parent pid and start time of a process, from /proc. The start time
/// tells a remembered pid apart from a later process that reused it.
#[cfg(unix)]
fn proc_facts(pid: u32) -> Option<(u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit(") ").next()?.split_whitespace().collect();
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.parse().ok()?))
}

/// Every descendant of each root, as (pid, start time). One /proc scan
/// serves all roots. Empty where there is no /proc to scan.
fn snapshot(roots: &[u32]) -> Vec<Vec<(u32, u64)>> {
    #[cfg(not(unix))]
    {
        return roots.iter().map(|_| Vec::new()).collect();
    }
    #[cfg(unix)]
    {
        use std::collections::{HashMap, HashSet};
        let mut children: HashMap<u32, Vec<(u32, u64)>> = HashMap::new();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                if let Some((ppid, started)) = proc_facts(pid) {
                    children.entry(ppid).or_default().push((pid, started));
                }
            }
        }
        roots
            .iter()
            .map(|root| {
                let mut tree = Vec::new();
                let mut seen: HashSet<u32> = HashSet::from([*root]);
                let mut stack = vec![*root];
                while let Some(at) = stack.pop() {
                    for &(pid, started) in children.get(&at).into_iter().flatten() {
                        if seen.insert(pid) {
                            tree.push((pid, started));
                            stack.push(pid);
                        }
                    }
                }
                tree
            })
            .collect()
    }
}

/// Signal remembered descendants that are still the same processes.
/// Their own groups go too: a descendant may lead one.
fn signal_tree(tree: &[(u32, u64)], hard: bool) {
    #[cfg(unix)]
    unsafe {
        for &(pid, started) in tree {
            if proc_facts(pid).map(|facts| facts.1) != Some(started) {
                continue;
            }
            let pid = pid as libc::pid_t;
            if hard {
                libc::kill(pid, libc::SIGKILL);
                libc::killpg(pid, libc::SIGKILL);
            } else {
                libc::kill(pid, libc::SIGTERM);
                libc::killpg(pid, libc::SIGTERM);
                libc::kill(pid, libc::SIGHUP);
                libc::killpg(pid, libc::SIGHUP);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (tree, hard);
    }
}

impl Mux {
    pub fn new(sink: Sink) -> Mux {
        Mux {
            panes: Vec::new(),
            bus: Arc::default(),
            next_id: 1,
            sink,
            tree_looked: None,
        }
    }

    pub fn event(&mut self, kind: &str, pane: &str, detail: impl Into<String>) {
        self.bus.publish(kind, pane, detail);
    }

    pub fn get(&self, id: u64) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.id == id)
    }

    /// The newest pane with this name.
    pub fn named(&mut self, name: &str) -> Option<&mut Pane> {
        self.panes.iter_mut().rev().find(|p| p.name == name)
    }

    pub fn spawn(&mut self, spec: SpawnSpec) -> Result<u64, String> {
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", spec.name);
        let Some(program) = spec.argv.first() else {
            return Err(fail(&"no command"));
        };
        if self.panes.iter().any(|p| p.name == spec.name && p.alive()) {
            return Err(fail(&"a pane with this name is already running"));
        }
        let (cols, rows) = (spec.cols.clamp(20, 500), spec.rows.clamp(5, 200));
        let pair = native_pty_system()
            .openpty(PtySize {
                cols,
                rows,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| fail(&e))?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(&spec.argv[1..]);
        cmd.cwd(&spec.cwd);
        cmd.env_clear();
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let mut terminal = Terminal::new(TerminalOptions {
            cols,
            rows,
            max_scrollback: SCROLLBACK_BYTES,
        })
        .map_err(|e| fail(&e))?;
        // Programs ask the terminal questions; the answers go back to them.
        let replies = Rc::new(RefCell::new(Vec::new()));
        let sink_replies = replies.clone();
        terminal
            .on_pty_write(move |_, data| sink_replies.borrow_mut().extend_from_slice(data))
            .map_err(|e| fail(&e))?;
        let render = RenderState::new().map_err(|e| fail(&e))?;

        let mut reader = pair.master.try_clone_reader().map_err(|e| fail(&e))?;
        let mut writer = pair.master.take_writer().map_err(|e| fail(&e))?;
        let mut child = pair.slave.spawn_command(cmd).map_err(|e| fail(&e))?;
        drop(pair.slave);
        let pid = child.process_id();
        let id = self.next_id;
        self.next_id += 1;

        let sink = self.sink.clone();
        let (drained_tx, drained) = channel::<()>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink(MuxMsg::Output(id, buf[..n].to_vec()));
            }
            let _ = drained_tx.send(());
        });
        let sink = self.sink.clone();
        std::thread::spawn(move || {
            let code = child.wait().map(|s| s.exit_code() as i32).unwrap_or(-1);
            // Let the last output arrive first; a grandchild may keep the PTY.
            let _ = drained.recv_timeout(Duration::from_millis(500));
            sink(MuxMsg::Exit(id, code));
        });
        let (input, queued) = channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for data in queued {
                if writer
                    .write_all(&data)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        });

        let now = Instant::now();
        // A sandboxed program is recorded as itself, not as its launcher.
        let mut argv = spec.argv;
        if argv.get(1).is_some_and(|a| a == "__bunker") {
            argv.drain(..argv.len().min(4));
        }
        // A unit's brief is an argument too; keep the log to one short line.
        let line = argv.join(" ");
        let line: String = line
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        self.event("spawned", &spec.name, line);
        self.panes.push(Pane {
            id,
            name: spec.name,
            argv,
            tag: spec.tag,
            cols,
            rows,
            pid,
            exit: None,
            note: String::new(),
            rev: 1,
            started: now,
            last_change: now,
            screen_hash: 0,
            kill_at: None,
            tree: Vec::new(),
            fresh: false,
            looked: now,
            terminal,
            render,
            replies,
            input: Some(input),
            master: Some(pair.master),
        });
        self.prune();
        Ok(id)
    }

    /// A pane with no process: H1 feeds its screen itself with [`Mux::feed`]
    /// and ends it with [`Mux::finish`].
    pub fn open(&mut self, name: &str, tag: Tag, cols: u16, rows: u16) -> Result<u64, String> {
        let fail = |e: &dyn std::fmt::Display| format!("{name}: {e}");
        if self.panes.iter().any(|p| p.name == name && p.alive()) {
            return Err(fail(&"a pane with this name is already running"));
        }
        let (cols, rows) = (cols.clamp(20, 500), rows.clamp(5, 200));
        let mut terminal = Terminal::new(TerminalOptions {
            cols,
            rows,
            max_scrollback: SCROLLBACK_BYTES,
        })
        .map_err(|e| fail(&e))?;
        let replies = Rc::new(RefCell::new(Vec::new()));
        let sink_replies = replies.clone();
        terminal
            .on_pty_write(move |_, data| sink_replies.borrow_mut().extend_from_slice(data))
            .map_err(|e| fail(&e))?;
        let render = RenderState::new().map_err(|e| fail(&e))?;
        let id = self.next_id;
        self.next_id += 1;
        let now = Instant::now();
        self.panes.push(Pane {
            id,
            name: name.to_owned(),
            argv: Vec::new(),
            tag,
            cols,
            rows,
            pid: None,
            exit: None,
            note: String::new(),
            rev: 1,
            started: now,
            last_change: now,
            screen_hash: 0,
            kill_at: None,
            tree: Vec::new(),
            fresh: false,
            looked: now,
            terminal,
            render,
            replies,
            input: None,
            master: None,
        });
        self.prune();
        Ok(id)
    }

    /// Write text to a pane's screen, as process output would arrive.
    pub fn feed(&mut self, id: u64, text: &str) {
        let Some(pane) = self.get_mut(id) else { return };
        pane.terminal
            .vt_write(text.replace('\n', "\r\n").as_bytes());
        let replies = std::mem::take(&mut *pane.replies.borrow_mut());
        if !replies.is_empty()
            && let Some(input) = &pane.input
        {
            let _ = input.send(replies);
        }
        pane.rev += 1;
        pane.fresh = true;
    }

    /// End a pane, as a process exit does.
    pub fn finish(&mut self, id: u64, code: i32) {
        let Some(pane) = self.get_mut(id) else { return };
        if pane.exit.is_some() {
            return;
        }
        // The leader is gone; whatever it left running is an orphan now.
        // End the whole tree, not only the group: a setsid child is in
        // neither the group nor, any longer, anyone's descendant list.
        let (pid, tree) = (pane.pid, std::mem::take(&mut pane.tree));
        pane.look();
        pane.exit = Some(code);
        pane.kill_at = None;
        pane.rev += 1;
        let name = pane.name.clone();
        let note = pane.note.clone();
        let detail = if note.is_empty() {
            format!("code {code}")
        } else {
            note
        };
        if let Some(pid) = pid {
            signal(pid, true);
        }
        signal_tree(&tree, true);
        self.event("exited", &name, detail);
    }

    fn prune(&mut self) {
        let dead = self.panes.iter().filter(|p| !p.alive()).count();
        let mut drop = dead.saturating_sub(DEAD_PANES_KEPT);
        self.panes.retain(|p| {
            let goes = !p.alive() && drop > 0;
            drop -= usize::from(goes);
            !goes
        });
    }

    pub fn handle(&mut self, msg: MuxMsg) {
        match msg {
            MuxMsg::Output(id, data) => {
                let Some(pane) = self.get_mut(id) else { return };
                pane.terminal.vt_write(&data);
                let replies = std::mem::take(&mut *pane.replies.borrow_mut());
                if !replies.is_empty()
                    && let Some(input) = &pane.input
                {
                    let _ = input.send(replies);
                }
                pane.rev += 1;
                // Reading the screen costs far more than feeding it, so it is
                // compared on a timer, not for every chunk.
                pane.fresh = true;
            }
            MuxMsg::Exit(id, code) => self.finish(id, code),
        }
    }

    pub fn send(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        match self.named(name) {
            Some(p) if p.alive() => match &p.input {
                Some(input) => input.send(data.to_vec()).map_err(|e| e.to_string()),
                None => Err(format!("{name} takes no typed input")),
            },
            Some(_) => Err(format!("{name} has exited")),
            None => Err(format!("no pane named {name}")),
        }
    }

    /// Change a terminal's size; the program in it is told.
    pub fn resize(&mut self, name: &str, cols: u16, rows: u16) -> Result<(), String> {
        let pane = self.named(name).filter(|p| p.alive());
        let pane = pane.ok_or_else(|| format!("no running pane named {name}"))?;
        let (cols, rows) = (cols.clamp(20, 500), rows.clamp(5, 200));
        pane.terminal
            .resize(cols, rows, 0, 0)
            .map_err(|e| e.to_string())?;
        if let Some(master) = &pane.master {
            master
                .resize(PtySize {
                    cols,
                    rows,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| e.to_string())?;
        }
        (pane.cols, pane.rows) = (cols, rows);
        pane.rev += 1;
        Ok(())
    }

    /// Ask a pane to stop; `tick` forces it if it does not.
    pub fn kill(&mut self, id: u64, why: &str) {
        let Some(pane) = self.get_mut(id) else { return };
        if !pane.alive() || pane.kill_at.is_some() {
            return;
        }
        pane.note = why.to_owned();
        pane.kill_at = Some(Instant::now() + KILL_GRACE);
        pane.rev += 1;
        if let Some(pid) = pane.pid {
            pane.tree = snapshot(&[pid]).pop().unwrap_or_default();
        }
        let (pid, name, tree) = (pane.pid, pane.name.clone(), pane.tree.clone());
        if let Some(pid) = pid {
            signal(pid, false);
        }
        signal_tree(&tree, false);
        let kind = if why.starts_with("KIA") {
            "killed"
        } else {
            "stopped"
        };
        self.event(kind, &name, why);
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        // Remember each live pane's tree while its leader can still name
        // it; after the leader exits the children belong to no one.
        if self
            .tree_looked
            .is_none_or(|t| now.duration_since(t) >= LOOK_EVERY)
        {
            self.tree_looked = Some(now);
            let roots: Vec<u32> = self
                .panes
                .iter()
                .filter(|p| p.alive())
                .filter_map(|p| p.pid)
                .collect();
            if !roots.is_empty() {
                let mut trees = snapshot(&roots).into_iter();
                for pane in &mut self.panes {
                    if pane.alive() && pane.pid.is_some() {
                        pane.tree = trees.next().unwrap_or_default();
                    }
                }
            }
        }
        for pane in &mut self.panes {
            if pane.fresh && pane.looked.elapsed() >= LOOK_EVERY {
                pane.look();
            }
            if pane.kill_at.is_some_and(|t| now >= t) {
                pane.kill_at = Some(now + KILL_GRACE);
                if let Some(pid) = pane.pid {
                    pane.tree = snapshot(&[pid]).pop().unwrap_or_default();
                    signal(pid, true);
                }
                let tree = pane.tree.clone();
                signal_tree(&tree, true);
            }
        }
    }

    pub fn kill_all(&mut self) {
        let ids: Vec<u64> = self
            .panes
            .iter()
            .filter(|p| p.alive())
            .map(|p| p.id)
            .collect();
        for id in ids {
            self.kill(id, "h1 down");
        }
    }
}
