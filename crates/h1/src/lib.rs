mod adopt;
mod agent_start;
mod agents;
mod audit;
mod bp_proto;
pub mod canvas_layout;
pub mod canvas_links;
pub(crate) mod canvas_spawn;
pub mod canvas_view;
mod commander;
mod commands;
mod conpty;
mod control;
mod daemon;
mod doctor;
pub mod engine;
pub mod engine_classify;
pub mod engine_config;
pub mod engine_houses;
pub mod engine_log;
pub mod engine_loop;
pub mod engine_plan;
pub mod engine_produce;
pub mod engine_stalled;
pub mod engine_unit;
mod fleet;
pub mod fold;
mod hub;
mod ipc;
mod keys;
mod lifecycle;
mod map;
#[cfg(test)]
mod map_overlay_tests;
mod mesh;
mod observe;
mod panels;
mod plan_overlay;
mod portcmd;
mod produce;
mod produce_bp;
mod relations;
mod resources;
mod scope;
mod secretcmd;
mod session;
mod signals;
mod state;
mod tokens;
pub mod tombstone;
pub mod track;
mod web;
#[cfg(windows)]
mod windows_killer;
mod wire;
pub use ::battleplan;

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow};
use clap::{Args, Parser, Subcommand};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// What `run` sends to the child when its piped stdin ends: Ctrl-D on a Unix terminal. A Windows
/// console ignores Ctrl-D; it ends input on Ctrl-Z followed by Enter.
#[cfg(not(windows))]
const END_OF_INPUT: &[u8] = &[0x04];
#[cfg(windows)]
const END_OF_INPUT: &[u8] = &[0x1a, 0x0d];

#[derive(Debug, Parser)]
#[command(
    name = "h1",
    version,
    about = "Test and control interactive CLI programs through a pseudo-terminal",
    after_help = "EXAMPLES:\n  h1 run -- python3 -i\n  h1 host -r pi.jsonl -- pi\n  h1 send -e 'Hello'\n  h1 screen\n  h1 attach\n\nRecordings contain all input and output and may contain secrets."
)]
pub struct Cli {
    /// Target mesh node (`local`, `omarchy`, `bourbon`, or `all`).
    #[arg(long, global = true, value_name = "NODE|all")]
    node: Option<String>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run or manage the persistent per-node h1 daemon (owns hosted PTYs, ring buffers, and event bus).
    Daemon(daemon::DaemonArgs),
    /// Run a command and proxy this process's input/output.
    Run(RunArgs),
    /// Host a PTY that separate h1 calls can control.
    Host(HostArgs),
    /// Send text or control keys to a hosted PTY.
    Send(SendArgs),
    /// Type text and Enter, wait until the screen stops changing, then print it (send + wait + screen).
    Ask(AskArgs),
    /// Print the current rendered screen of a hosted PTY.
    Screen(ScreenArgs),
    /// Attach this terminal to a hosted PTY.
    Attach(AttachArgs),
    /// Adopt a running foreign agent into h1 by resuming its session in a new hosted session.
    Adopt(AdoptArgs),
    /// Show a hosted PTY in the foreground, opening a terminal when needed.
    Foreground(ForegroundArgs),
    /// Resolve the socket path used by the shorthand commands.
    Socket(SocketAliasArgs),
    /// Start a hosted program in its own visible window and name the session (spec 007).
    Open(OpenArgs),
    /// Start Claude Code hosted in an h1 session, attached to this terminal.
    Claude(AgentStartArgs),
    /// Start Pi hosted in an h1 session, attached to this terminal.
    Pi(AgentStartArgs),
    /// Start opencode hosted in an h1 session, attached to this terminal.
    Opencode(AgentStartArgs),
    /// Start Codex hosted in an h1 session, attached to this terminal.
    Codex(AgentStartArgs),
    /// Start Antigravity (agy) hosted in an h1 session, attached to this terminal.
    Agy(AgentStartArgs),
    /// Start Droid hosted in an h1 session, attached to this terminal.
    Droid(AgentStartArgs),
    /// List the named sessions that are running.
    List(ListArgs),
    /// Show whether a session is working, asking or stalled, and its size and age.
    Status(StatusArgs),
    /// Find every agent instance on this machine (labs, Claude Code sessions including this one, Pi, opencode, codex, ...).
    Agents(agents::AgentsArgs),
    /// Live SC2-inspired battlefield map showing command center, productions, upgrades, units, zones, edges and alerts.
    Map(map::MapArgs),
    /// Diagnose rename/migration problems: print the registry dir in use, whether the pre-rename registries (home dir and temp dir) still hold sessions, which h1 and old-named binaries and a retired labctl are on PATH, whether the h1-orchestrator skill links resolve, whether retired lab-commander links remain, whether old-named processes are still running. Exit 1 if anything needs attention.
    Doctor(DoctorArgs),
    /// End a session: stop its program and its host.
    Stop(StopArgs),
    /// Send named keys (Enter, Down, Esc, Ctrl-C, Down*3, ...) to a session.
    Key(KeyArgs),
    /// Block until the screen is idle, shows a pattern, shows a dialog, or the program exits.
    Wait(WaitArgs),
    /// Renew a named session in place: send its new_cmd, wait for its ready pattern, then re-arm it with the last lines of its resume log and its brief.
    Renew(RenewCmdArgs),
    /// Recover a session whose host is gone but whose registry record remains: reopen it with its recorded command, cwd and settings, then re-arm it like renew.
    Recover(RecoverCmdArgs),
    /// Print an event whenever a session starts asking, stalls, or ends.
    Watch(WatchArgs),
    /// Emit or listen for signals between sessions.
    Signal(signals::SignalArgs),
    /// Declare, list, remove and draw relations between sessions.
    Relation(relations::RelationArgs),
    /// Subscribe to the state changes of sessions.
    Event(relations::EventArgs),
    /// Start a named agent lab.
    Spawn(commander::SpawnArgs),
    /// Record a lab checkpoint in the persistent ledger.
    Checkpoint(commander::NoteArgs),
    /// Record a decision in the persistent ledger.
    Decide(commander::NoteArgs),
    /// Print recent checkpoint and decision ledger entries.
    Ledger(commander::LedgerArgs),
    /// Close a lab and its hosted process.
    Close(commander::CloseArgs),
    /// Resume a lab from recent ledger notes.
    Resume(commander::ResumeArgs),
    /// Record a resource (worktree, clone, tmp dir, port or process) as owned by a run.
    Alloc(AllocArgs),
    /// List listening ports, claim a free one for a run, or ask who holds a port.
    Ports(portcmd::PortsArgs),
    /// Manage h1's own encrypted credential store (NAMESPACE.KEY secrets).
    Secret(secretcmd::SecretArgs),
    /// Compare what changed in the working tree with what a run's harnesses declared they own, and optionally run their acceptance commands.
    Audit(audit::AuditArgs),
    /// Stop sessions that finished their work and have been idle for the ttl.
    Reap(lifecycle::ReapArgs),
    /// Run the engine loop from a .bp plan file (dry-run by default).
    ProducePlan(engine_produce::ProduceArgs),
    /// Re-arm sessions that failed: API or proxy error, program exited, host gone, stalled or spinning.
    Guard(lifecycle::GuardArgs),
    /// Show the tokens sessions have used, read from the harness's own transcripts.
    Tokens(tokens::TokensArgs),
    /// Release resources recorded for a run (all runs when --run is omitted).
    Release(ReleaseArgs),
    /// Garbage-collect resources: the same release operation, called by teardown.
    Gc(RunFilterArgs),
    /// List the resources recorded for runs, with their age.
    Resources(RunFilterArgs),
    /// Reconcile a declarative fleet (`h1.toml`/`h1.yaml`) to match desired state idempotently.
    Apply(fleet::ApplyArgs),
    /// Detect drift between a declarative fleet manifest (`h1.toml`/`h1.yaml`) and live sessions (exits non-zero on drift).
    Drift(fleet::DriftArgs),
    /// Tear down all managed sessions of a declarative fleet in reverse DAG order and release ports/locks.
    Destroy(fleet::DestroyArgs),
    /// Stamp N workers from one node definition, spread across answering providers.
    Produce(produce::ProduceArgs),
    /// Battleplan (.bp) team commands, formerly the standalone h1 tool, now retired:
    /// check, fmt, plan, graph, up, down, vault, runs, trace.
    #[command(flatten)]
    Battleplan(crate::battleplan::cli::Cmd),
}

#[derive(Debug, Args)]
struct RunArgs {
    #[command(flatten)]
    terminal: TerminalArgs,
    /// Command and arguments. Place these after `--`.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<OsString>,
}

#[derive(Debug, Args)]
struct HostArgs {
    #[command(flatten)]
    terminal: TerminalArgs,
    /// Control socket (`-s`, on Windows only a name mapped to a private named pipe) or a session
    /// name (`-n`, which also lists the session in `list`).
    #[command(flatten)]
    target: SocketArgs,
    /// Also display the TUI and accept keyboard input in this terminal.
    #[arg(long)]
    stdio: bool,
    /// Title for this terminal window (with --stdio).
    #[arg(long, value_name = "TEXT")]
    title: Option<String>,
    /// Resize this console window to the terminal size (Windows, with --stdio).
    #[arg(long)]
    fit_window: bool,
    /// Keep QuickEdit on in a --stdio window (Windows). Off by default: a click in a QuickEdit
    /// console starts a selection that freezes the hosted program.
    #[arg(long)]
    quick_edit: bool,
    #[command(flatten)]
    graph: GraphArgs,
    #[command(flatten)]
    renew: RenewArgs,
    /// Command and arguments. Place these after `--`.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<OsString>,
}

/// Session hierarchy and model metadata.
#[derive(Debug, Args, Clone, Default)]
struct GraphArgs {
    /// Role in the lab hierarchy, for example `manager` or `worker`. Optional metadata for readers.
    #[arg(long, value_name = "ROLE")]
    role: Option<String>,
    /// Session that opened this one. Defaults to $H1_SELF, which every hosted program
    /// gets, so a worker opened from inside a manager lab is attached to it automatically.
    #[arg(long, value_name = "NAME")]
    parent: Option<String>,
    /// Model metadata (`provider/id`).
    #[arg(long = "model", value_name = "PROVIDER/ID")]
    model: Option<String>,
}

/// Renew-with-context settings stored in the session registry by `open`/`host`.
/// Paths and settings only: file contents and secret values are never stored.
#[derive(Debug, Args, Clone, Default)]
struct RenewArgs {
    /// Brief file stored in the registry for renew (absolute path).
    #[arg(long, value_name = "FILE")]
    brief: Option<String>,
    /// Resume/status log file stored in the registry for renew (absolute path).
    #[arg(long = "resume-log", value_name = "FILE")]
    resume_log: Option<String>,
    /// Command that starts a fresh session in the hosted program, for renew. Defaults to `/new`.
    #[arg(long = "new-cmd", value_name = "TEXT")]
    new_cmd: Option<String>,
    /// Regex the screen must match before renew re-arms the session.
    #[arg(long = "ready-regex", value_name = "RE")]
    ready_regex: Option<String>,
    /// Re-arm by itself when the new-session command is typed and submitted in the lab. Off by default.
    #[arg(long = "auto-rearm")]
    auto_rearm: bool,
}

#[derive(Debug, Args)]
struct TerminalArgs {
    /// Write input, output, and exit events as JSON Lines.
    #[arg(long, short = 'r', value_name = "PATH")]
    record: Option<PathBuf>,
    /// Terminal width in columns.
    #[arg(long, short = 'C', default_value_t = 80)]
    cols: u16,
    /// Terminal height in rows.
    #[arg(long, short = 'R', default_value_t = 24)]
    rows: u16,
    /// Directory the program starts in. Defaults to this process's current directory.
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Environment variable for the program, NAME=VALUE. Repeat for more than one.
    #[arg(long = "env", value_name = "NAME=VALUE", value_parser = parse_env)]
    env: Vec<(String, String)>,
}

fn parse_env(text: &str) -> std::result::Result<(String, String), String> {
    match text.split_once('=') {
        Some((name, value)) if !name.is_empty() && !name.contains(['\0', '=']) => {
            Ok((name.to_owned(), value.to_owned()))
        }
        _ => Err("write NAME=VALUE".to_owned()),
    }
}

#[derive(Debug, Args, Clone, Default)]
struct SocketArgs {
    /// Local socket of the running host (the same value that was given to `host`).
    #[arg(long, short = 's', value_name = "PATH", conflicts_with = "name")]
    socket: Option<PathBuf>,
    /// Session name given to `host --name` or `open --name`; replaces an absolute socket path.
    #[arg(long, short = 'n', value_name = "NAME")]
    name: Option<String>,
}

impl SocketArgs {
    /// `-s`, else `-n`, else $H1_SOCKET, else $H1_NAME, else the default socket.
    fn path(&self) -> Result<PathBuf> {
        self.resolve(
            env::var_os("H1_SOCKET").filter(|value| !value.is_empty()),
            env::var("H1_NAME").ok().filter(|value| !value.is_empty()),
        )
    }

    fn resolve(&self, env_socket: Option<OsString>, env_name: Option<String>) -> Result<PathBuf> {
        if let Some(socket) = &self.socket {
            return Ok(socket.clone());
        }
        if let Some(name) = &self.name {
            return session::socket_for(name);
        }
        if env_socket.is_some() {
            return Ok(default_socket());
        }
        match env_name {
            Some(name) => session::socket_for(&name),
            None => Ok(default_socket()),
        }
    }
}

#[derive(Debug, Args)]
struct SocketAliasArgs {
    /// Print only the path, without explanatory text.
    #[arg(long, short = 'p')]
    path_only: bool,
}

#[derive(Debug, Args)]
struct AttachArgs {
    #[command(flatten)]
    connection: SocketArgs,
    /// Milliseconds between screen refreshes.
    #[arg(long, default_value_t = 100)]
    interval_ms: u64,
    /// Terminal app to open for `foreground` from a non-terminal context.
    /// Defaults to $H1_TERMINAL, then Ghostty on macOS.
    #[arg(long, value_name = "NAME")]
    terminal: Option<String>,
    /// Adopt the running agent with this pid or name instead of attaching to a hosted PTY.
    #[arg(long, value_name = "PID|NAME")]
    agent: Option<String>,
}

#[derive(Debug, Args)]
struct AdoptArgs {
    /// Pid or name of the running agent to adopt.
    #[arg(value_name = "PID|NAME")]
    target: String,
    /// Name for the new h1 session. Defaults to `adopt-<kind>-<pid>`.
    #[arg(long, short = 'n', value_name = "NAME")]
    name: Option<String>,
    /// Host the resumed session in the background instead of attaching to it.
    #[arg(long)]
    detached: bool,
    /// Bridge to a standalone desktop window (Hyprland/Wayland or bourbon RPC) without restarting it.
    #[arg(long)]
    bridge: bool,
    /// With `--bridge` (or standalone target), send this message to the window without restarting it.
    #[arg(long = "send", value_name = "TEXT")]
    bridge_send: Option<String>,
}

#[derive(Debug, Args)]
struct ForegroundArgs {
    #[command(flatten)]
    attach: AttachArgs,
    /// Terminal width in columns when a command is given.
    #[arg(long, short = 'C', default_value_t = 120)]
    cols: u16,
    /// Terminal height in rows when a command is given.
    #[arg(long, short = 'R', default_value_t = 36)]
    rows: u16,
    /// Optional command to host first, e.g. `foreground -- pi`. Place it after `--`.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<OsString>,
}

/// How text is typed into the program (spec 007). Many TUIs read a fast burst of characters as a
/// paste and swallow the Enter that follows it, so typing can be paced.
#[derive(Debug, Args, Default)]
struct TypingArgs {
    /// Type the way a person would: 50 characters at a time, 150 ms apart, and wait 800 ms before Enter.
    #[arg(long)]
    paced: bool,
    /// Send this many characters at a time (0 sends everything at once).
    #[arg(long, value_name = "N")]
    chunk: Option<usize>,
    /// Pause between chunks, in milliseconds.
    #[arg(long, value_name = "MS")]
    pause_ms: Option<u64>,
    /// Pause before the Enter key, in milliseconds.
    #[arg(long, value_name = "MS")]
    enter_delay_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Typing {
    chunk: usize,
    pause: Duration,
    enter_delay: Duration,
}

impl TypingArgs {
    fn resolve(&self) -> Typing {
        let (chunk, pause, enter_delay) = if self.paced {
            (50, 150, 800)
        } else {
            (0, 0, 0)
        };
        Typing {
            chunk: self.chunk.unwrap_or(chunk),
            pause: Duration::from_millis(self.pause_ms.unwrap_or(pause)),
            enter_delay: Duration::from_millis(self.enter_delay_ms.unwrap_or(enter_delay)),
        }
    }
}

#[derive(Debug, Args)]
struct AskArgs {
    /// Commander lab name (use `--lab NAME` when addressing a lab).
    #[arg(long = "lab", value_name = "NAME")]
    lab_name: Option<String>,
    #[command(flatten)]
    connection: SocketArgs,
    /// Text to type, followed by Enter. Omit to only wait for the screen to settle.
    #[arg(default_value = "", conflicts_with = "file")]
    text: String,
    /// Read the text to type from a file (no shell quoting, any length).
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
    #[command(flatten)]
    typing: TypingArgs,
    /// The screen counts as settled after it stays unchanged this many milliseconds.
    #[arg(long, short = 'i', default_value_t = 1500)]
    idle_ms: u64,
    /// Instead of settling, wait until this regular expression matches the screen. Repeatable.
    #[arg(long, value_name = "REGEX")]
    until: Vec<String>,
    /// Instead of settling, wait until a question or permission dialog is showing.
    #[arg(long)]
    asking: bool,
    /// Give up waiting and print the screen after this many seconds (exit status 124).
    #[arg(long, short = 't', default_value_t = 120)]
    timeout: u64,
    /// Print only the last N non-empty lines of the screen (0 prints all of it).
    #[arg(long, default_value_t = 0, value_name = "N")]
    tail: usize,
}

#[derive(Debug, Args)]
struct SendArgs {
    /// Commander lab name (use `--lab NAME` when addressing a lab).
    #[arg(long = "lab", value_name = "NAME")]
    lab_name: Option<String>,
    #[command(flatten)]
    connection: SocketArgs,
    /// Text to type. Exact UTF-8 bytes are sent.
    #[arg(default_value = "", conflicts_with_all = ["file", "stdin", "from_clipboard"])]
    text: String,
    /// Read the text to type from a file (no shell quoting, any length).
    #[arg(long, value_name = "PATH", conflicts_with_all = ["stdin", "from_clipboard"])]
    file: Option<PathBuf>,
    /// Read the text to type from standard input (safe for large multi-line prompts).
    #[arg(long, conflicts_with_all = ["file", "from_clipboard"])]
    stdin: bool,
    /// Read the text to type from the system clipboard (wl-paste / xclip / pbpaste / PowerShell).
    #[arg(long = "from-clipboard", conflicts_with_all = ["file", "stdin"])]
    from_clipboard: bool,
    /// Wrap the payload in bracketed paste (`\x1b[200~...\x1b[201~`) so long prompts never mangle.
    #[arg(long = "bracketed-paste", conflicts_with = "no_bracketed_paste")]
    bracketed_paste: bool,
    /// Disable automatic bracketed paste even when the hosted program enabled DEC mode 2004.
    #[arg(long = "no-bracketed-paste")]
    no_bracketed_paste: bool,
    /// Milliseconds to let the TUI absorb pasted text before pressing Enter (default 100ms for bracketed paste).
    #[arg(long = "settle-ms", value_name = "MS")]
    settle_ms: Option<u64>,
    #[command(flatten)]
    typing: TypingArgs,
    /// Named key to press after the text: Enter, Esc, Down, Ctrl-C, Down*3 ... Repeatable, in order.
    #[arg(
        long = "key",
        short = 'k',
        value_name = "KEY",
        allow_hyphen_values = true
    )]
    keys: Vec<String>,
    /// Append a terminal Enter key (carriage return).
    #[arg(long, short = 'e')]
    enter: bool,
    /// Submit the prompt with Enter after settle delay (alias for `-e` with safe settle timing).
    #[arg(long, conflicts_with = "no_submit")]
    submit: bool,
    /// Do not send Enter after typing/pasting, overriding `-e`.
    #[arg(long = "no-submit")]
    no_submit: bool,
    /// Append Ctrl-C.
    #[arg(long, short = 'c')]
    ctrl_c: bool,
    /// Append Ctrl-D.
    #[arg(long, short = 'd')]
    ctrl_d: bool,
}

#[derive(Debug, Args)]
struct ScreenArgs {
    /// Commander lab name for `screen LAB`.
    #[arg(value_name = "LAB")]
    lab_name: Option<String>,
    #[command(flatten)]
    connection: SocketArgs,
    /// Print only the last N non-empty lines.
    #[arg(long, value_name = "N")]
    tail: Option<usize>,
    /// Drop empty lines and trailing spaces.
    #[arg(long)]
    compact: bool,
    /// Print JSON: lines, size, cursor, title and cursor mode; with --spans also the coloured runs.
    #[arg(long)]
    json: bool,
    /// With --json, include runs of cells that are not in the default colours or style. This is how
    /// grey suggestion text is told from typed text.
    #[arg(long, requires = "json")]
    spans: bool,
}

#[derive(Debug, Args)]
struct KeyArgs {
    #[command(flatten)]
    connection: SocketArgs,
    /// Keys in order, for example `Down Down Enter`; `Down*3` repeats; a single character is itself.
    #[arg(required = true, allow_hyphen_values = true, value_name = "KEY")]
    keys: Vec<String>,
}

#[derive(Debug, Args)]
struct WaitArgs {
    /// Commander lab name (when supplied positionally).
    #[arg(value_name = "LAB")]
    lab_name: Option<String>,
    #[command(flatten)]
    connection: SocketArgs,
    /// No output for this many milliseconds.
    #[arg(long, short = 'i', value_name = "MS")]
    idle_ms: Option<u64>,
    /// The screen shows this regular expression. Repeatable: all must match.
    #[arg(long = "for", short = 'f', value_name = "REGEX")]
    patterns: Vec<String>,
    /// A question or permission dialog is showing.
    #[arg(long)]
    asking: bool,
    /// This regular expression is no longer on the screen. Repeatable.
    #[arg(long, value_name = "REGEX")]
    gone: Vec<String>,
    /// Give up after this many seconds (exit status 124).
    #[arg(long, short = 't', default_value_t = 120)]
    timeout: u64,
    /// Print the last N non-empty lines of the screen when done (0 prints all of it).
    #[arg(long, default_value_t = 12, value_name = "N")]
    tail: usize,
    /// Print nothing; the exit status says what happened.
    #[arg(long, short = 'q')]
    quiet: bool,
}

#[derive(Debug, Args)]
struct RenewCmdArgs {
    /// Session name given to `host --name` or `open --name`.
    #[arg(long, short = 'n', value_name = "NAME", required = true)]
    name: String,
    /// Brief file to re-arm with, overriding the brief stored at `open` time.
    #[arg(long, value_name = "FILE")]
    brief: Option<String>,
    /// Give up each wait after this many seconds.
    #[arg(long, short = 't', default_value_t = 30, value_name = "SECONDS")]
    timeout: u64,
}

#[derive(Debug, Args)]
struct RecoverCmdArgs {
    /// Session name given to `host --name` or `open --name`.
    #[arg(
        long,
        short = 'n',
        value_name = "NAME",
        required_unless_present = "all"
    )]
    name: Option<String>,
    /// Recover every session that has a record but no host.
    #[arg(long, conflicts_with = "name")]
    all: bool,
    /// Give up each wait after this many seconds.
    #[arg(long, short = 't', default_value_t = 30, value_name = "SECONDS")]
    timeout: u64,
}

#[derive(Debug, Args)]
struct WatchArgs {
    #[command(flatten)]
    connection: SocketArgs,
    /// States to report, comma separated: working, asking, stalled, gone.
    #[arg(long, default_value = "asking,stalled,gone", value_name = "STATES")]
    only: String,
    /// A session with no output for this long (and no dialog) is `stalled`.
    #[arg(long, default_value_t = 8000, value_name = "MS")]
    stalled_ms: u64,
    /// Time between looks at the screen.
    #[arg(long, default_value_t = 1000, value_name = "MS")]
    interval_ms: u64,
    /// Lines of the screen to print with an event.
    #[arg(long, default_value_t = 12, value_name = "N")]
    tail: usize,
    /// One JSON object per line instead of text.
    #[arg(long)]
    json: bool,
    /// Exit after the first reported event.
    #[arg(long)]
    once: bool,
    /// Re-arm sessions that stall (only sessions whose registry entry has auto_rearm set).
    #[arg(long)]
    rearm: bool,
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// Commander lab name (when supplied positionally); otherwise inspect a host socket.
    #[arg(value_name = "LAB")]
    lab_name: Option<String>,
    #[command(flatten)]
    connection: SocketArgs,
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
    /// A session with no output for this long (and no dialog) is `stalled`.
    #[arg(long, default_value_t = 8000, value_name = "MS")]
    stalled_ms: u64,
}

#[derive(Debug, Args)]
struct StopArgs {
    #[command(flatten)]
    connection: SocketArgs,
    /// Seconds to wait for the host to go away before escalating to force-kill.
    #[arg(long, short = 't', default_value_t = 5)]
    timeout: u64,
    /// Immediately SIGKILL the process group and reap socket/registry without waiting.
    #[arg(long, short = 'f')]
    force: bool,
}

#[derive(Debug, Args)]
struct DoctorArgs {
    /// Also print the exact shell command that would fix each fixable finding (print only, never executed).
    #[arg(long)]
    fix_hints: bool,
    /// Validate DIR as a system-one package directory and store it for later picks, then diagnose.
    #[arg(long, value_name = "DIR")]
    set_system_one: Option<PathBuf>,
    /// Also probe remote mesh nodes (`omarchy`, `bourbon`, etc.) for reachability and daemon health.
    #[arg(long)]
    nodes: bool,
}

#[derive(Debug, Args)]
struct ListArgs {
    /// Print JSON instead of a table.
    #[arg(long)]
    json: bool,
    /// Also show registry entries whose host no longer answers (they are removed otherwise).
    #[arg(long)]
    all: bool,
    /// Quiet time (ms) after which a session counts as stalled.
    #[arg(long, default_value_t = 8000, value_name = "MS")]
    stalled_ms: u64,
    /// Include role and model columns in the table output.
    #[arg(long)]
    wide: bool,
}

#[derive(Debug, Args)]
struct AllocArgs {
    /// Resource kind: worktree|clone|tmp|port|proc.
    #[arg(value_name = "KIND")]
    kind: String,
    /// Resource value: a path, a port number or a process id, by kind.
    #[arg(value_name = "VALUE")]
    value: String,
    /// The run that owns this resource.
    #[arg(long, value_name = "RUN")]
    run: String,
}

#[derive(Debug, Args)]
struct RunFilterArgs {
    /// Only act on resources owned by this run.
    #[arg(long, value_name = "RUN")]
    run: Option<String>,
}

#[derive(Debug, Args)]
struct ReleaseArgs {
    /// Only act on resources owned by this run.
    #[arg(long, value_name = "RUN")]
    run: Option<String>,
    /// Only resources of this kind (worktree, clone, tmp, port, proc).
    #[arg(long, value_name = "KIND", requires = "run")]
    kind: Option<String>,
    /// Only the resource with this exact value, as `h1 resources` shows it.
    #[arg(long, value_name = "VALUE", requires = "kind")]
    value: Option<String>,
}

#[derive(Debug, Args)]
struct OpenArgs {
    /// Session name: `-n NAME` reaches it afterwards. Defaults to `lab-<process id>`.
    #[arg(long, short = 'n', value_name = "NAME")]
    name: Option<String>,
    /// Window title. Defaults to `h1: NAME`.
    #[arg(long, value_name = "TEXT")]
    title: Option<String>,
    /// Terminal width in columns (also the width of the window on Windows).
    #[arg(long, short = 'C', default_value_t = 150)]
    cols: u16,
    /// Terminal height in rows.
    #[arg(long, short = 'R', default_value_t = 40)]
    rows: u16,
    /// Directory the program starts in. Defaults to this process's current directory.
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Environment variable for the program, NAME=VALUE. Repeatable.
    #[arg(long = "env", value_name = "NAME=VALUE", value_parser = parse_env)]
    env: Vec<(String, String)>,
    /// Write input, output, and exit events as JSON Lines.
    #[arg(long, short = 'r', value_name = "PATH")]
    record: Option<PathBuf>,
    /// Do not open a window: host in the background (control it with send, ask, screen, key, wait).
    #[arg(long)]
    detached: bool,
    /// Keep QuickEdit on in the window (Windows).
    #[arg(long)]
    quick_edit: bool,
    /// Terminal app to open on macOS and Linux. Defaults to $H1_TERMINAL.
    #[arg(long, value_name = "NAME")]
    terminal: Option<String>,
    /// Seconds to wait until the session answers.
    #[arg(long, default_value_t = 30, value_name = "S")]
    timeout: u64,
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    graph: GraphArgs,
    #[command(flatten)]
    renew: RenewArgs,
    /// Program and arguments. Place these after `--`.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<OsString>,
}

/// Shared arguments for the builtin agent start commands (`claude`, `pi`,
/// `opencode`, `codex`, `agy`): which session name, detached or attached, where the
/// program starts, optional hierarchy/model metadata, and passthrough arguments.
#[derive(Debug, Args)]
struct AgentStartArgs {
    /// Session name: `-n NAME` reaches it afterwards. Defaults to the agent kind (`claude`, `pi`, ...).
    #[arg(long, short = 'n', value_name = "NAME")]
    name: Option<String>,
    /// Do not open a window: host in the background (control it with send, ask, screen, key, wait).
    #[arg(long)]
    detached: bool,
    /// Directory the program starts in. Defaults to this process's current directory.
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    #[command(flatten)]
    graph: GraphArgs,
    /// Arguments for the agent program. Place these after `--`.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<OsString>,
}

/// Process start-up that must happen before any child is spawned. On Windows it stops this
/// process's standard handles from being inherited: otherwise every command that starts another
/// h1 (`recover`, `up`, `adopt`, the agent start commands) hands the caller's output pipe down to
/// the long-lived host, and whoever reads that output waits until the host ends. Children that
/// should share stdio still get it, because `Stdio::inherit` passes explicit duplicates.
pub fn prepare_process() {
    conpty::stop_inheriting_std_handles();
}

pub fn execute(cli: Cli) -> Result<i32> {
    if let Some(node) = cli.node.as_deref() {
        let local_name = mesh::local_node_name();
        if node == "all" {
            let raw_args: Vec<String> = env::args().skip(1).collect();
            let sub = match &cli.command {
                Commands::List(_) => "list",
                Commands::Agents(_) => "agents",
                Commands::Map(_) => "map",
                Commands::Doctor(_) => "doctor",
                _ => "other",
            };
            return mesh::run_all_nodes(sub, &raw_args);
        } else if node != "local" && node != local_name {
            let raw_args: Vec<String> = env::args().skip(1).collect();
            return mesh::forward_to_node(node, &raw_args);
        }
    }
    match cli.command {
        Commands::Daemon(args) => daemon::run(args),
        Commands::Run(args) => run(args),
        Commands::Host(args) => host(args),
        Commands::Send(args) => match args.lab_name.clone() {
            Some(name) => commander::send(&name, &args.text, args.enter),
            None => commands::send(args),
        },
        Commands::Ask(args) => match args.lab_name.clone() {
            Some(name) => commander::ask(&name, &args.text),
            None => commands::ask(args),
        },
        Commands::Screen(args) => match args.lab_name.clone() {
            Some(name) => commander::screen(&name),
            None => commands::screen(args),
        },
        Commands::Attach(args) => match args.agent.clone() {
            Some(target) => adopt::run(&target, None, false, false, None),
            None => attach(args),
        },
        Commands::Adopt(args) => adopt::run(
            &args.target,
            args.name.clone(),
            args.detached,
            args.bridge,
            args.bridge_send.as_deref(),
        ),
        Commands::Foreground(args) => foreground(args),
        Commands::Socket(args) => print_default_socket(args),
        Commands::Open(args) => commands::open(args),
        Commands::Claude(args) => agent_start::run("claude", args),
        Commands::Pi(args) => agent_start::run("pi", args),
        Commands::Opencode(args) => agent_start::run("opencode", args),
        Commands::Codex(args) => agent_start::run("codex", args),
        Commands::Agy(args) => agent_start::run("agy", args),
        Commands::Droid(args) => agent_start::run("droid", args),
        Commands::List(args) => commands::list(args),
        Commands::Status(args) => match args.lab_name {
            Some(name) => commander::status(&name),
            None => commands::status(args),
        },
        Commands::Stop(args) => commands::stop(args),
        Commands::Doctor(args) => {
            doctor::run(args.fix_hints, args.set_system_one.as_deref(), args.nodes)
        }
        Commands::Agents(args) => agents::run(args),
        Commands::Map(args) => map::run(args),
        Commands::Key(args) => commands::key(args),
        Commands::Wait(args) => match args.lab_name {
            Some(name) => commander::wait(&name, args.timeout, args.idle_ms.unwrap_or(1000)),
            None => commands::wait(args),
        },
        Commands::Watch(args) => commands::watch(args),
        Commands::Signal(args) => signals::run(args),
        Commands::Relation(args) => relations::run_relation(args),
        Commands::Event(args) => relations::run_event(args),
        Commands::Spawn(args) => commander::spawn(args),
        Commands::Checkpoint(args) => commander::checkpoint(args),
        Commands::Decide(args) => commander::decide(args),
        Commands::Ledger(args) => commander::ledger(args),
        Commands::Close(args) => commander::close(args),
        Commands::Resume(args) => commander::resume(args),
        Commands::Alloc(args) => alloc_resource(args),
        Commands::Audit(args) => audit::run(args),
        Commands::Reap(args) => lifecycle::reap(args),
        Commands::ProducePlan(args) => engine_produce::run(args),
        Commands::Guard(args) => lifecycle::guard(args),
        Commands::Tokens(args) => tokens::run(args),
        Commands::Ports(args) => portcmd::run(args),
        Commands::Secret(args) => secretcmd::run(args),
        Commands::Release(args) => release_resources(args),
        Commands::Gc(args) => release_resources(ReleaseArgs {
            run: args.run,
            kind: None,
            value: None,
        }),
        Commands::Resources(args) => list_resources(args),
        Commands::Renew(args) => commands::renew(args),
        Commands::Recover(args) => commands::recover(args),
        Commands::Apply(args) => fleet::apply(args),
        Commands::Drift(args) => fleet::drift(args),
        Commands::Destroy(args) => fleet::destroy(args),
        Commands::Produce(args) => produce::run(args),
        Commands::Battleplan(crate::battleplan::cli::Cmd::Plan(ref plan_args))
            if fleet::is_fleet_plan(plan_args) =>
        {
            fleet::plan(plan_args)
        }
        Commands::Battleplan(cmd) => Ok(crate::battleplan::cli::run(cmd)),
    }
}

fn alloc_resource(args: AllocArgs) -> Result<i32> {
    let kind = match resources::Kind::parse(&args.kind) {
        Ok(kind) => kind,
        Err(_) => {
            eprintln!(
                "alloc: unknown kind '{}' (want worktree|clone|tmp|port|proc)",
                args.kind
            );
            return Ok(2);
        }
    };
    let value = resources::absolute_value(kind, &args.value, &env::current_dir()?);
    // The check and the claim are one transaction: two runs asking for one port at once get one
    // winner. Listeners are not consulted here; `h1 ports alloc` is the path that looks at them.
    let port = (kind == resources::Kind::Port)
        .then(|| args.value.trim().parse::<u16>().ok())
        .flatten();
    let outcome = resources::transact(&session::session_dir(), |items| {
        if let Some(port) = port
            && let Some(owner) = portcmd::claimed_by_other(items, port, &args.run)
        {
            return Ok(Err((port, owner)));
        }
        Ok(Ok(resources::claim(items, kind, &value, &args.run)))
    })?;
    let record = match outcome {
        Ok(record) => record,
        Err((port, owner)) => {
            eprintln!(
                "alloc: port {port} is already claimed by run {owner}; use `h1 ports alloc --run {}` to get a free one",
                args.run
            );
            return Ok(1);
        }
    };
    println!(
        "alloc {} {} run={}",
        record.kind.as_str(),
        record.value,
        record.run
    );
    Ok(0)
}

fn release_resources(args: ReleaseArgs) -> Result<i32> {
    let kind = args
        .kind
        .as_deref()
        .map(resources::Kind::parse)
        .transpose()
        .map_err(|e| anyhow!(e))?;
    let released = resources::release_matching(
        &session::session_dir(),
        args.run.as_deref(),
        kind,
        args.value.as_deref(),
    )?;
    if released.freed.is_empty() && released.kept.is_empty() {
        println!("no resources released");
    }
    for record in &released.freed {
        println!(
            "released {} {} run={}",
            record.kind.as_str(),
            record.value,
            record.run
        );
    }
    for (record, reason) in &released.kept {
        println!(
            "kept {} {} run={} ({reason})",
            record.kind.as_str(),
            record.value,
            record.run
        );
    }
    Ok(0)
}

fn list_resources(args: RunFilterArgs) -> Result<i32> {
    let items = resources::load(&session::session_dir())?;
    let now = resources::now_unix();
    let mut shown = 0;
    for record in &items {
        if args.run.as_ref().is_some_and(|run| run != &record.run) {
            continue;
        }
        println!(
            "{} {} run={} age={}s",
            record.kind.as_str(),
            record.value,
            record.run,
            resources::age_secs(record, now)
        );
        shown += 1;
    }
    if shown == 0 {
        println!("no resources");
    }
    Ok(0)
}

fn default_socket() -> PathBuf {
    default_socket_from(
        env::var_os("H1_SOCKET"),
        env::var_os("XDG_RUNTIME_DIR"),
        env::var_os("TMPDIR"),
        env::temp_dir(),
    )
}

fn default_socket_from(
    explicit: Option<OsString>,
    xdg_runtime_dir: Option<OsString>,
    tmpdir: Option<OsString>,
    system_temp: PathBuf,
) -> PathBuf {
    if let Some(path) = explicit.filter(|value| !value.is_empty()) {
        return PathBuf::from(path);
    }
    let base = xdg_runtime_dir
        .or(tmpdir)
        .map(PathBuf::from)
        .unwrap_or(system_temp);
    base.join("h1.sock")
}

fn prepare_socket_parent(socket: &Path) -> Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    if let Some(parent) = socket
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create socket directory {}", parent.display()))?;
    }
    Ok(())
}

fn print_default_socket(args: SocketAliasArgs) -> Result<i32> {
    let socket = default_socket();
    if args.path_only {
        println!("{}", socket.display());
    } else {
        println!("default socket: {}", socket.display());
        println!("override with H1_SOCKET or --socket PATH");
    }
    Ok(0)
}

fn validate_terminal(args: &TerminalArgs) -> Result<()> {
    if args.cols == 0 || args.rows == 0 {
        return Err(anyhow!(
            "terminal rows and columns must be greater than zero"
        ));
    }
    Ok(())
}

fn create_recorder(
    args: &TerminalArgs,
    command: &[OsString],
) -> Result<Option<Arc<Mutex<Recorder>>>> {
    let recorder = args
        .record
        .clone()
        .map(Recorder::create)
        .transpose()?
        .map(|value| Arc::new(Mutex::new(value)));
    if let Some(recorder) = &recorder {
        recorder.lock().unwrap().event(json!({
            "type": "header",
            "command": command.iter().map(|s| s.to_string_lossy()).collect::<Vec<_>>(),
            "cols": args.cols,
            "rows": args.rows,
        }))?;
    }
    Ok(recorder)
}

struct Pty {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    reader: Box<dyn Read + Send>,
    /// Must stay alive until the child has exited: on Windows, dropping it closes the
    /// pseudo-console and kills the child.
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
}

/// Lets the control socket resize the PTY without keeping it alive: the pump drops the strong
/// reference when the child exits, which on Windows must really close the pseudo-console.
type Resizer = std::sync::Weak<Mutex<Box<dyn MasterPty + Send>>>;

impl Pty {
    fn resizer(&self) -> Resizer {
        Arc::downgrade(&self.master)
    }

    /// Ends the child from another thread (the control socket's `stop`).
    fn killer(&self) -> Result<Box<dyn portable_pty::ChildKiller + Send + Sync>> {
        #[cfg(windows)]
        {
            windows_killer::clone_killer(&*self.child)
                .context("failed to clone the child process handle")
        }
        #[cfg(not(windows))]
        {
            Ok(self.child.clone_killer())
        }
    }
}

/// The PTY and the writer for its input. Dropping the last reference to the writer makes it send
/// a final newline and end-of-file to the child, so the caller decides who owns it.
fn open_pty(args: &TerminalArgs, child_command: &[OsString]) -> Result<(Pty, SharedWriter)> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: args.rows,
            cols: args.cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("failed to open pseudo-terminal")?;
    let mut command = CommandBuilder::new(&child_command[0]);
    // On Windows portable-pty rebuilds the environment from the registry, so the hosted program
    // would lose this process's PATH and every other variable set in the calling shell (a venv,
    // Git Bash's tools, an agent's own PATH). Pass the environment through as on Unix.
    #[cfg(windows)]
    {
        command.env_clear();
        for (name, value) in std::env::vars_os() {
            command.env(name, value);
        }
    }
    command.cwd(match &args.cwd {
        // portable-pty falls back to the home directory for a missing cwd; never run somewhere else.
        Some(directory) if !directory.is_dir() => {
            anyhow::bail!("working directory {} does not exist", directory.display())
        }
        Some(directory) => directory.clone(),
        None => std::env::current_dir().context("failed to resolve current directory")?,
    });
    // The store passphrase unlocks every credential h1 holds: an agent must not inherit it.
    command.env_remove("H1_STORE_PASSPHRASE");
    for (name, value) in &args.env {
        command.env(name, value);
    }
    for arg in &child_command[1..] {
        command.arg(arg);
    }
    let child = pair
        .slave
        .spawn_command(command)
        .with_context(|| format!("failed to start {:?}", child_command[0]))?;
    drop(pair.slave);
    let reader = pair
        .master
        .try_clone_reader()
        .context("failed to open PTY output")?;
    let writer = pair
        .master
        .take_writer()
        .context("failed to open PTY input")?;
    let pty = Pty {
        child,
        reader,
        master: Arc::new(Mutex::new(pair.master)),
    };
    Ok((pty, Arc::new(Mutex::new(writer))))
}

fn run(args: RunArgs) -> Result<i32> {
    validate_terminal(&args.terminal)?;
    let recorder = create_recorder(&args.terminal, &args.command)?;
    let (pty, writer) = open_pty(&args.terminal, &args.command)?;
    let handshake_input = handshake_input(&writer);

    let stdin_is_terminal = io::stdin().is_terminal();
    let _raw_mode = RawModeGuard::new(stdin_is_terminal)?;
    let _console = conpty::ConsoleModes::enable(stdin_is_terminal, io::stdout().is_terminal());
    let input_recorder = recorder.clone();
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0_u8; 8192];
        loop {
            let count = match stdin.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            if let Some(recorder) = &input_recorder {
                let _ = recorder.lock().unwrap().chunk("input", &buffer[..count]);
            }
            let mut output = writer.lock().unwrap();
            if output.write_all(&buffer[..count]).is_err() || output.flush().is_err() {
                return;
            }
        }
        if !stdin_is_terminal {
            let mut output = writer.lock().unwrap();
            let _ = output.write_all(END_OF_INPUT);
            let _ = output.flush();
        }
    });

    let mut stdout = io::stdout().lock();
    let code = pty.pump(handshake_input, |bytes| {
        stdout.write_all(bytes)?;
        stdout.flush()?;
        if let Some(recorder) = &recorder {
            recorder.lock().unwrap().chunk("output", bytes)?;
        }
        Ok(())
    })?;
    record_exit(recorder, code)
}

fn host(mut args: HostArgs) -> Result<i32> {
    validate_terminal(&args.terminal)?;
    if let Some(name) = &args.target.name {
        // The hosted program learns its own name, so labs it opens know who their parent is.
        args.terminal.env.push(("H1_SELF".into(), name.clone()));
    }
    if args.stdio {
        conpty::adopt_own_console();
    }
    let socket = args.target.path()?;
    let recorder = create_recorder(&args.terminal, &args.command)?;
    let (pty, writer) = open_pty(&args.terminal, &args.command)?;
    let child_pid = pty.child.process_id();
    let resizer = pty.resizer();
    let killer = pty.killer()?;
    let parser = Arc::new(Mutex::new(vt100::Parser::new(
        args.terminal.rows,
        args.terminal.cols,
        0,
    )));
    let stopped = Arc::new(AtomicBool::new(false));
    prepare_socket_parent(&socket)?;
    let listener = ipc::bind(&socket)?;

    let command_words: Vec<String> = args
        .command
        .iter()
        .map(|word| word.to_string_lossy().into_owned())
        .collect();
    let working_directory = args
        .terminal
        .cwd
        .clone()
        .or_else(|| env::current_dir().ok())
        .map(|path| path.display().to_string());
    // A named session is listed by `list` for as long as this host runs; the guard removes the entry.
    let _registration = match &args.target.name {
        Some(name) => Some(session::register(&session::Entry {
            name: name.clone(),
            pid: std::process::id(),
            socket: socket.display().to_string(),
            command: command_words.clone(),
            cwd: working_directory.clone(),
            title: args.title.clone(),
            cols: args.terminal.cols,
            rows: args.terminal.rows,
            started_ms: now_ms() as u64,
            role: args.graph.role.clone(),
            parent: args
                .graph
                .parent
                .clone()
                .or_else(|| env::var("H1_SELF").ok())
                .filter(|parent| !parent.is_empty() && Some(parent) != args.target.name.as_ref()),
            model: args.graph.model.clone(),
            brief: args.renew.brief.clone(),
            resume_log: args.renew.resume_log.clone(),
            new_cmd: args.renew.new_cmd.clone(),
            ready_regex: args.renew.ready_regex.clone(),
            auto_rearm: args.renew.auto_rearm,
            env_names: args
                .terminal
                .env
                .iter()
                .map(|(name, _value)| name.clone())
                .filter(|name| name != "H1_SELF")
                .collect(),
            child_pid,
            daemon: false,
        })?),
        None => None,
    };

    let shared = Arc::new(control::HostShared {
        writer: writer.clone(),
        hub: Arc::new(crate::hub::Hub::new()),
        global_hub: None,
        parser: parser.clone(),
        ring: control::HostShared::new_ring(),
        attach_subs: Mutex::new(Vec::new()),
        output_notify: Arc::new((Mutex::new(0), std::sync::Condvar::new())),
        guard_config: Mutex::new(None),
        guard_runtime: Mutex::new(control::GuardRuntime {
            active_model: args.graph.model.clone(),
            ..Default::default()
        }),
        resizer,
        recorder: recorder.clone(),
        stopped: stopped.clone(),
        activity: Mutex::new(control::Activity {
            last_output: Instant::now(),
            bytes: 0,
        }),
        exit_code: Mutex::new(None),
        killer: Mutex::new(killer),
        child_pid,
        daemon_managed: false,
        info: control::HostInfo {
            name: args.target.name.clone(),
            title: args.title.clone(),
            command: command_words,
            cwd: working_directory,
            started_ms: now_ms() as u64,
            pid: std::process::id(),
        },
        started: Instant::now(),
        handlers: AtomicUsize::new(0),
        watch: (args.renew.auto_rearm && args.target.name.is_some()).then(|| {
            control::InputWatch::new(
                args.renew
                    .new_cmd
                    .as_deref()
                    .filter(|c| !c.trim().is_empty())
                    .unwrap_or("/new"),
            )
        }),
    });
    observe::start(&shared);
    let listener_thread = {
        let shared = shared.clone();
        thread::spawn(move || control::serve_socket(listener, shared))
    };

    let stdin_is_terminal = io::stdin().is_terminal();
    let stdout_is_terminal = io::stdout().is_terminal();
    if args.stdio {
        if let Some(title) = &args.title {
            conpty::set_title(title);
        }
        if args.fit_window && stdout_is_terminal {
            conpty::fit_window(args.terminal.cols, args.terminal.rows);
        }
    }
    let _raw_mode = RawModeGuard::new(args.stdio && stdin_is_terminal)?;
    if args.stdio {
        let terminal_writer = writer.clone();
        let terminal_recorder = recorder.clone();
        let terminal_shared = shared.clone();
        thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buffer = [0_u8; 8192];
            loop {
                let count = match stdin.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                if let Some(recorder) = &terminal_recorder {
                    let _ = recorder.lock().unwrap().chunk("input", &buffer[..count]);
                }
                {
                    let mut output = terminal_writer.lock().unwrap();
                    if output.write_all(&buffer[..count]).is_err() || output.flush().is_err() {
                        break;
                    }
                }
                control::watch_input(&terminal_shared, &buffer[..count]);
            }
        });
    }

    let (console_input, console_output) = (
        args.stdio && stdin_is_terminal,
        args.stdio && stdout_is_terminal,
    );
    // A window a person watches loses QuickEdit: a click would otherwise start a selection that
    // freezes the hosted program (spec 007).
    let _console = if args.stdio && !args.quick_edit {
        conpty::ConsoleModes::enable_window(console_input, console_output)
    } else {
        conpty::ConsoleModes::enable(console_input, console_output)
    };

    let mut stdout = io::stdout().lock();
    // A title given with --title is not replaced by the one the hosted program sets.
    let mut title_filter = (args.stdio && args.title.is_some()).then(conpty::TitleFilter::default);
    let code = pty.pump(handshake_input(&writer), |bytes| {
        shared.note_output(bytes);
        parser.lock().unwrap().process(bytes);
        if args.stdio {
            match title_filter.as_mut() {
                Some(filter) => stdout.write_all(&filter.filter(bytes))?,
                None => stdout.write_all(bytes)?,
            }
            stdout.flush()?;
        }
        if let Some(recorder) = &recorder {
            recorder.lock().unwrap().chunk("output", bytes)?;
        }
        Ok(())
    })?;

    let code = record_exit(recorder, code)?;
    *shared.exit_code.lock().unwrap() = Some(code);
    shared.notify_state_change();
    observe::finish(&shared, code);
    // Keep answering for a moment so that a `wait` or `status` can read the final screen and the exit code.
    thread::sleep(Duration::from_millis(120));
    stopped.store(true, Ordering::Release);
    shared.notify_state_change();
    shared.hub.close();
    let _ = listener_thread.join();
    let _ = fs::remove_file(&socket);
    Ok(code)
}

/// The writer that answers conhost's handshake, which is needed on Windows only. It must not be
/// kept elsewhere: on Unix, dropping the last reference to the writer is what sends the child its
/// final end-of-file, and that has to stay with whoever owns the writer (the stdin thread in `run`).
fn handshake_input(writer: &SharedWriter) -> Option<SharedWriter> {
    cfg!(windows).then(|| writer.clone())
}

impl Pty {
    /// Passes the child's output to `consume` until it ends, then reaps the child and returns its
    /// exit code. `input` is where the answer to conhost's handshake goes (see [`handshake_input`]).
    fn pump(
        self,
        input: Option<SharedWriter>,
        mut consume: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<i32> {
        let Pty {
            mut child,
            mut reader,
            master,
        } = self;
        let mut handshake = conpty::HandshakeFilter::default();
        let mut consume = |bytes: &[u8]| -> Result<()> {
            if !cfg!(windows) {
                return consume(bytes);
            }
            let (bytes, reply) = handshake.filter(bytes);
            if reply && let Some(input) = &input {
                let mut input = input.lock().unwrap();
                input.write_all(conpty::CURSOR_REPLY)?;
                input.flush()?;
            }
            if bytes.is_empty() {
                return Ok(());
            }
            consume(&bytes)
        };

        // Windows: the output only ends once the pseudo-console is closed, which also kills the
        // child, so it is closed from here as soon as the child has exited.
        #[cfg(windows)]
        let status = {
            let waiter = thread::spawn(move || {
                let status = child.wait();
                drop(master);
                status
            });
            copy_output(&mut reader, &mut consume)?;
            waiter
                .join()
                .map_err(|_| anyhow!("child wait thread panicked"))?
        };
        #[cfg(not(windows))]
        let status = {
            copy_output(&mut reader, &mut consume)?;
            let status = child.wait();
            drop(master);
            status
        };
        let status = status.context("failed to wait for child command")?;
        Ok(status.exit_code() as i32)
    }
}

fn copy_output(reader: &mut dyn Read, mut consume: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => consume(&buffer[..count])?,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error).context("failed to read PTY output"),
        }
    }
    Ok(())
}

fn record_exit(recorder: Option<Arc<Mutex<Recorder>>>, code: i32) -> Result<i32> {
    if let Some(recorder) = &recorder {
        recorder
            .lock()
            .unwrap()
            .event(json!({ "type": "exit", "code": code }))?;
    }
    Ok(code)
}

fn foreground(args: ForegroundArgs) -> Result<i32> {
    let socket = args.attach.connection.path()?;
    if !args.command.is_empty() {
        host_detached(&socket, args.cols, args.rows, &args.command)?;
    }
    if io::stdin().is_terminal() {
        return attach(args.attach);
    }
    open_attach_terminal(&socket, args.attach.terminal.as_deref())?;
    println!("opened foreground attach for {}", socket.display());
    Ok(0)
}

/// Start `host` in the background and wait until its socket answers.
fn host_detached(socket: &Path, cols: u16, rows: u16, command: &[OsString]) -> Result<()> {
    let exe = env::current_exe().context("failed to resolve h1 executable")?;
    let mut host = Command::new(exe);
    host.arg("host")
        .arg("-s")
        .arg(socket)
        .arg("-C")
        .arg(cols.to_string())
        .arg("-R")
        .arg(rows.to_string())
        .arg("--")
        .args(command)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut host, 0);
    conpty::stop_inheriting_std_handles();
    host.spawn().context("failed to start host")?;
    for _ in 0..50 {
        if request(socket, json!({ "op": "screen" })).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(anyhow!("host did not become ready on {}", socket.display()))
}

fn open_attach_terminal(socket: &Path, terminal: Option<&str>) -> Result<()> {
    open_terminal_window(
        &[
            "attach".into(),
            "-s".into(),
            socket.to_string_lossy().into_owned(),
        ],
        terminal,
    )
}

/// Open the default terminal (Ghostty on macOS) in a new window running `h1 ARGV...`.
pub(crate) fn open_terminal_window(argv: &[String], terminal: Option<&str>) -> Result<()> {
    let exe = env::current_exe().context("failed to resolve h1 executable")?;
    let terminal = terminal
        .map(str::to_owned)
        .or_else(|| env::var("H1_TERMINAL").ok())
        .filter(|value| !value.trim().is_empty());
    open_terminal_impl(&exe, argv, terminal.as_deref())
}

#[cfg(target_os = "macos")]
fn open_terminal_impl(exe: &Path, argv: &[String], terminal: Option<&str>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let words = argv
        .iter()
        .map(|word| shell_quote(word))
        .collect::<Vec<_>>()
        .join(" ");

    let terminal = terminal.unwrap_or("ghostty").to_ascii_lowercase();
    if terminal == "ghostty" {
        for ghostty in [
            Path::new("/Applications/Ghostty.app/Contents/MacOS/ghostty"),
            Path::new("/opt/homebrew/bin/ghostty"),
            Path::new("/usr/local/bin/ghostty"),
        ] {
            if ghostty.exists() {
                // A separate Ghostty process opens at the default position, on top of the existing
                // window; cascade each new one so it stays visible.
                let offset = 40 * (std::process::id() % 8) as i32;
                // `-e` makes Ghostty ask "Allow Ghostty to execute ...?" on every launch. A command
                // set from a config file does not, so write one and layer it over the user's config.
                prune_old_ghostty_configs();
                let config =
                    env::temp_dir().join(format!("h1-ghostty-{}.conf", std::process::id()));
                fs::write(
                    &config,
                    format!(
                        "command = {} {}\nconfirm-close-surface = false\nquit-after-last-window-closed = true\nwindow-save-state = never\nwindow-position-x = {}\nwindow-position-y = {}\nwindow-width = {}\nwindow-height = {}\ntitle = {}\n",
                        shell_quote(&exe.to_string_lossy()),
                        words,
                        80 + offset,
                        80 + offset,
                        120,
                        36,
                        "h1",
                    ),
                )
                .with_context(|| format!("failed to write {}", config.display()))?;
                Command::new(ghostty)
                    .arg(format!("--config-file={}", config.display()))
                    .spawn()
                    .context("failed to open Ghostty foreground attach")?;
                // `foreground` is commonly invoked by a background agent process. Starting
                // Ghostty directly creates the surface but does not reliably make its app
                // frontmost, so explicitly activate it after launching the attach window.
                let _ = Command::new("open").args(["-a", "Ghostty"]).status();
                return Ok(());
            }
        }
        return Err(anyhow!(
            "Ghostty was requested but no Ghostty executable was found"
        ));
    }

    // Terminal.app fallback: it opens executable .command files.
    let script = env::temp_dir().join(format!("h1-attach-{}.command", std::process::id()));
    let body = format!(
        "#!/bin/sh\nexec {} {}\n",
        shell_quote(&exe.to_string_lossy()),
        words,
    );
    fs::write(&script, body).with_context(|| format!("failed to write {}", script.display()))?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to mark {} executable", script.display()))?;
    Command::new("open")
        .args(["-a", "Terminal"])
        .arg(&script)
        .spawn()
        .context("failed to open Terminal.app")?;
    // Ensure the newly opened terminal is surfaced even when this command was launched
    // without a foreground GUI context.
    let _ = Command::new("open").args(["-a", "Terminal"]).status();
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_terminal_prefix(program: &str) -> &'static [&'static str] {
    let base = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    match base {
        "xdg-terminal-exec" => &[],
        "gnome-terminal" | "kitty" => &["--"],
        "wezterm" => &["start", "--"],
        _ => &["-e"],
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_terminal_impl(exe: &Path, argv: &[String], terminal: Option<&str>) -> Result<()> {
    if let Some(terminal) = terminal {
        Command::new(terminal)
            .args(linux_terminal_prefix(terminal))
            .arg(exe)
            .args(argv)
            .spawn()
            .with_context(|| format!("failed to open terminal {terminal}"))?;
        return Ok(());
    }
    let env_terminal = env::var("TERMINAL").ok().filter(|v| !v.trim().is_empty());
    let mut candidates: Vec<&str> = Vec::with_capacity(11);
    if let Some(term) = env_terminal.as_deref() {
        candidates.push(term);
    }
    for program in [
        "xdg-terminal-exec",
        "ghostty",
        "kitty",
        "alacritty",
        "foot",
        "wezterm",
        "x-terminal-emulator",
        "gnome-terminal",
        "konsole",
        "xterm",
    ] {
        if !candidates.contains(&program) {
            candidates.push(program);
        }
    }
    for program in candidates {
        let mut command = Command::new(program);
        command
            .args(linux_terminal_prefix(program))
            .arg(exe)
            .args(argv);
        if command.spawn().is_ok() {
            return Ok(());
        }
    }
    Err(anyhow!(
        "failed to find a terminal emulator for foreground attach (checked $TERMINAL and common Linux terminals)"
    ))
}

#[cfg(windows)]
fn open_terminal_impl(exe: &Path, argv: &[String], terminal: Option<&str>) -> Result<()> {
    Command::new(terminal.unwrap_or("cmd"))
        .args(["/C", "start", "", &exe.to_string_lossy()])
        .args(argv)
        .spawn()
        .context("failed to open a Windows Terminal window")?;
    Ok(())
}

/// Ghostty reads its config file once, at launch, so earlier windows' files are dead weight.
#[cfg(target_os = "macos")]
fn prune_old_ghostty_configs() {
    let cutoff = Duration::from_secs(10 * 60);
    for item in fs::read_dir(env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = item.file_name();
        let name = name.to_string_lossy();
        let stale = item
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > cutoff);
        if name.starts_with("h1-ghostty-") && name.ends_with(".conf") && stale {
            let _ = fs::remove_file(item.path());
        }
    }
}

#[cfg(target_os = "macos")]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn attach(args: AttachArgs) -> Result<i32> {
    let socket = args.connection.path()?;
    let interval = Duration::from_millis(args.interval_ms.max(16));
    let stopped = Arc::new(AtomicBool::new(false));
    let input_stopped = stopped.clone();
    let input_socket = socket.clone();

    let stdin_is_terminal = io::stdin().is_terminal();
    if !stdin_is_terminal {
        return Err(anyhow!(
            "attach requires terminal stdin; use `send` and `screen` for headless control"
        ));
    }
    eprintln!("attached to {}; press Ctrl-] to detach", socket.display());
    let stdout_is_terminal = io::stdout().is_terminal();
    // A window a person watches: QuickEdit off, so a click cannot freeze the attach (spec 007).
    let _console = conpty::ConsoleModes::enable_window(true, stdout_is_terminal);
    let _raw_mode = RawModeGuard::new(true)?;
    let mut stdout = io::stdout().lock();
    let mut last_screen = String::new();
    let mut size = sync_attached_size(&socket, None);

    // Prefer zero-latency push `attach_stream` (with instant replay); fall back to `screen_ansi` polling on older hosts.
    let stream_conn = open_attach_stream(&socket).ok();
    if stream_conn.is_none() {
        render_attached_screen(&socket, &mut stdout, &mut last_screen)?;
    }

    let input_thread = thread::spawn(move || -> Result<()> {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0_u8; 1024];
        while !input_stopped.load(Ordering::Acquire) {
            let count = stdin.read(&mut buffer).context("failed to read stdin")?;
            if count == 0 {
                input_stopped.store(true, Ordering::Release);
                break;
            }
            if let Some(position) = buffer[..count].iter().position(|byte| *byte == 0x1d) {
                if position > 0 {
                    request(
                        &input_socket,
                        json!({ "op": "send", "data": &buffer[..position] }),
                    )?;
                }
                input_stopped.store(true, Ordering::Release);
                break;
            }
            request(
                &input_socket,
                json!({ "op": "send", "data": &buffer[..count] }),
            )?;
        }
        Ok(())
    });

    if let Some((stream, replay)) = stream_conn {
        use base64::Engine as _;
        if !replay.is_empty() {
            write!(stdout, "\x1b[?2026h\x1b[?25l\x1b[H\x1b[2J")?;
            stdout.write_all(&replay)?;
            write!(stdout, "\x1b[?2026l")?;
            stdout.flush()?;
        }
        let (tx, rx) = mpsc::channel::<Option<Vec<u8>>>();
        thread::spawn(move || {
            let mut reader = BufReader::new(&stream);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                            continue;
                        };
                        if val.get("frame").and_then(Value::as_str) == Some("end") {
                            break;
                        }
                        if let Some(b64) = val.get("data_b64").and_then(Value::as_str)
                            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
                            && tx.send(Some(bytes)).is_err()
                        {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(None);
        });
        while !stopped.load(Ordering::Acquire) {
            size = sync_attached_size(&socket, size);
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Some(bytes)) => {
                    stdout.write_all(&bytes)?;
                    stdout.flush()?;
                }
                Ok(None) => {
                    stopped.store(true, Ordering::Release);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    stopped.store(true, Ordering::Release);
                    break;
                }
            }
        }
    } else {
        while !stopped.load(Ordering::Acquire) {
            size = sync_attached_size(&socket, size);
            if let Err(error) = render_attached_screen(&socket, &mut stdout, &mut last_screen) {
                stopped.store(true, Ordering::Release);
                if !last_screen.is_empty() {
                    writeln!(stdout)?;
                }
                eprintln!("detached: {error:#}");
                break;
            }
            thread::sleep(interval);
        }
    }
    stopped.store(true, Ordering::Release);
    if input_thread.is_finished() {
        input_thread.join().unwrap()?;
    }
    Ok(0)
}

fn open_attach_stream(socket: &Path) -> Result<(ipc::Stream, Vec<u8>)> {
    use base64::Engine as _;
    let stream = ipc::connect(socket)?;
    let mut msg = serde_json::to_vec(&json!({ "op": "attach_stream" }))?;
    msg.push(b'\n');
    (&stream).write_all(&msg)?;
    (&stream).flush()?;
    let mut reader = BufReader::new(&stream);
    let mut handshake = String::new();
    reader.read_line(&mut handshake)?;
    let val: Value = serde_json::from_str(handshake.trim())?;
    if val.get("ok").and_then(Value::as_bool) != Some(true)
        || val.get("stream").and_then(Value::as_bool) != Some(true)
    {
        anyhow::bail!("attach_stream not supported");
    }
    let replay = val
        .get("replay_b64")
        .and_then(Value::as_str)
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
        .unwrap_or_default();
    Ok((stream, replay))
}

/// Resizes the hosted PTY to this terminal's size when it changed, so the child lays itself out for
/// the window it is shown in. Returns the size last applied.
fn sync_attached_size(socket: &Path, last: Option<(u16, u16)>) -> Option<(u16, u16)> {
    let current = crossterm::terminal::size().ok()?;
    if Some(current) == last {
        return last;
    }
    let (cols, rows) = current;
    match request(
        socket,
        json!({ "op": "resize", "cols": cols, "rows": rows }),
    ) {
        Ok(_) => Some(current),
        Err(_) => last,
    }
}

fn render_attached_screen(
    socket: &Path,
    stdout: &mut impl Write,
    last_screen: &mut String,
) -> Result<()> {
    let mut response = request(socket, json!({ "op": "screen_ansi" }))?;
    let mut legacy = false;
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        // An older host without `screen_ansi`: plain text, with carriage returns for raw mode.
        response = request(socket, json!({ "op": "screen" }))?;
        legacy = true;
    }
    if let Some(contents) = response.get("screen").and_then(Value::as_str) {
        let legacy_text = contents.replace('\n', "\r\n");
        let contents = if legacy {
            legacy_text.as_str()
        } else {
            contents
        };
        if contents != last_screen {
            // Synchronized update, home, clear, then the formatted cells, cursor and visibility.
            write!(
                stdout,
                "\x1b[?2026h\x1b[?25l\x1b[H\x1b[2J{contents}\x1b[?2026l"
            )?;
            stdout.flush()?;
            last_screen.clear();
            last_screen.push_str(contents);
        }
    }
    Ok(())
}

fn request(socket: &Path, value: Value) -> Result<Value> {
    let stream = ipc::connect(socket)
        .with_context(|| format!("failed to connect to {}", socket.display()))?;
    let mut message = serde_json::to_vec(&value)?;
    message.push(b'\n');
    (&stream).write_all(&message)?;
    (&stream).flush()?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let response: Value = serde_json::from_str(&line).context("invalid host response")?;
    if !response.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        let message = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        if message.starts_with("unknown operation") {
            // A host from before the operation existed: callers fall back (spec 007).
            return Err(anyhow::Error::new(commands::UnknownOperation(
                message.to_owned(),
            )));
        }
        return Err(anyhow!("host rejected request: {message}"));
    }
    Ok(response)
}

struct RawModeGuard(bool);

impl RawModeGuard {
    fn new(enabled: bool) -> Result<Self> {
        if enabled {
            crossterm::terminal::enable_raw_mode().context("failed to enable terminal raw mode")?;
        }
        Ok(Self(enabled))
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.0 {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

struct Recorder {
    file: File,
    started_ms: u128,
}

impl Recorder {
    fn create(path: PathBuf) -> Result<Self> {
        Ok(Self {
            file: File::create(&path)
                .with_context(|| format!("failed to create recording {}", path.display()))?,
            started_ms: now_ms(),
        })
    }

    fn chunk(&mut self, stream: &str, bytes: &[u8]) -> Result<()> {
        self.event(json!({ "type": "chunk", "stream": stream, "data": bytes }))
    }

    fn event(&mut self, mut value: Value) -> Result<()> {
        value["at_ms"] = json!(now_ms().saturating_sub(self.started_ms));
        serde_json::to_writer(&mut self.file, &value)?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        Ok(())
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_child_flags_and_send_enter() {
        let cli = Cli::try_parse_from(["lab", "run", "--", "tool", "--flag", "value"])
            .expect("arguments should parse");
        match cli.command {
            Commands::Run(args) => assert_eq!(args.command, ["tool", "--flag", "value"]),
            _ => panic!("expected run command"),
        }
        let cli =
            Cli::try_parse_from(["lab", "send", "-s", "/tmp/test.sock", "-e", "hello"]).unwrap();
        match cli.command {
            Commands::Send(args) => {
                assert_eq!(args.text, "hello");
                assert!(args.enter);
            }
            _ => panic!("expected send command"),
        }
    }

    #[test]
    fn resolves_default_socket_precedence_and_defaults_socket() {
        assert_eq!(
            default_socket_from(
                Some(OsString::from("/chosen.sock")),
                Some(OsString::from("/xdg")),
                Some(OsString::from("/tmpdir")),
                PathBuf::from("/system"),
            ),
            PathBuf::from("/chosen.sock")
        );
        assert_eq!(
            default_socket_from(
                Some(OsString::new()),
                Some(OsString::from("/xdg")),
                Some(OsString::from("/tmpdir")),
                PathBuf::from("/system"),
            ),
            PathBuf::from("/xdg/h1.sock")
        );
        assert_eq!(
            default_socket_from(
                None,
                None,
                Some(OsString::from("/tmpdir")),
                PathBuf::from("/system")
            ),
            PathBuf::from("/tmpdir/h1.sock")
        );
        assert_eq!(
            default_socket_from(None, None, None, PathBuf::from("/system")),
            PathBuf::from("/system/h1.sock")
        );
        let cli = Cli::try_parse_from(["lab", "host", "--", "tool"]).unwrap();
        match cli.command {
            Commands::Host(args) => assert!(
                args.target
                    .resolve(None, None)
                    .unwrap()
                    .ends_with("h1.sock")
            ),
            _ => panic!("expected host command"),
        }

        let cli = Cli::try_parse_from(["lab", "send", "hello"]).unwrap();
        match cli.command {
            Commands::Send(args) => assert!(
                args.connection
                    .resolve(None, None)
                    .unwrap()
                    .ends_with("h1.sock")
            ),
            _ => panic!("expected send command"),
        }

        let cli = Cli::try_parse_from(["lab", "attach"]).unwrap();
        match cli.command {
            Commands::Attach(args) => {
                assert!(
                    args.connection
                        .resolve(None, None)
                        .unwrap()
                        .ends_with("h1.sock")
                )
            }
            _ => panic!("expected attach command"),
        }
    }

    #[test]
    fn parses_short_control_flags_and_requires_a_child_command() {
        let cli = Cli::try_parse_from(["lab", "send", "-e", "-c", "-d", "hello"]).unwrap();
        match cli.command {
            Commands::Send(args) => {
                assert_eq!(args.text, "hello");
                assert!(args.enter);
                assert!(args.ctrl_c);
                assert!(args.ctrl_d);
            }
            _ => panic!("expected send command"),
        }

        let cli = Cli::try_parse_from([
            "lab",
            "host",
            "-r",
            "out.jsonl",
            "-C",
            "100",
            "-R",
            "30",
            "--",
            "tool",
        ])
        .unwrap();
        match cli.command {
            Commands::Host(args) => {
                assert_eq!(args.terminal.record, Some(PathBuf::from("out.jsonl")));
                assert_eq!(args.terminal.cols, 100);
                assert_eq!(args.terminal.rows, 30);
            }
            _ => panic!("expected host command"),
        }
        assert!(Cli::try_parse_from(["lab", "run"]).is_err());
        assert!(Cli::try_parse_from(["lab", "host"]).is_err());
    }
}
