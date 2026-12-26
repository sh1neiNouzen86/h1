use clap::{Parser, Subcommand};
use h1::client::Client;
use h1::env::{self, Resolved, Vars};
use h1::mux::{SpawnSpec, Tag};
use h1::plan::{self, Check, Kind, Plan};
use h1::secrets::{self, Store};
use h1::versions::{GitVersions, VersionId, Versions, Who};
use h1::{
    bunker, daemon, history, logs, outbox, recall, recap, rules, sandbox, scope, sessions, signin,
    tally,
};
#[cfg(feature = "usage")]
use h1::{tracker, usage};
use serde_json::{Value, json};
#[cfg(feature = "usage")]
use std::io::Read;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "h1",
    version,
    about = "Environment, terminals, services and agents for one scope"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// The scope's environment: every variable, tool and anchor account
    Env {
        #[command(subcommand)]
        command: Option<EnvCmd>,
        /// Only what the scope declares or h1 sets
        #[arg(long)]
        declared: bool,
        /// Print a snapshot as JSON (secrets left out)
        #[arg(long)]
        json: bool,
    },
    /// Every command on this scope's PATH, or those a word finds
    Tools {
        /// Part of a name, or of what the manual says it does
        word: Option<String>,
        /// Show every match, not the first 40
        #[arg(long)]
        all: bool,
    },
    /// Secrets kept encrypted on this machine, handed out by name in a plan
    Secret {
        #[command(subcommand)]
        command: SecretCmd,
    },
    /// Read a project and print an h1.bp with tools and required variables
    Init {
        /// Target directory (default: current)
        dir: Option<PathBuf>,
        /// Write to DIR/h1.bp only if it does not exist
        #[arg(long)]
        write: bool,
    },
    /// Say whether this scope is all right, before, during or after a run, and
    /// what fixes what is not; changes and starts nothing
    Doctor {
        /// Target directory (default: current)
        dir: Option<PathBuf>,
    },
    /// Check a battle plan and show the production build, without starting it
    Plan {
        file: PathBuf,
        /// Set a plan variable: name=value
        #[arg(long = "var", value_parser = pair)]
        vars: Vec<(String, String)>,
    },
    /// Build a battle plan and run it
    Up {
        file: PathBuf,
        #[arg(long = "var", value_parser = pair)]
        vars: Vec<(String, String)>,
    },
    /// Pack this run into one bundle to move it to another machine
    Pack {
        /// Bundle file to write (default: h1-transfer.json in the scope)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Pack even with uncommitted changes in the work tree
        #[arg(long)]
        dirty: bool,
    },
    /// Restore a packed run into a checkout here; starts nothing
    Unpack {
        /// The bundle file from h1 pack
        file: PathBuf,
        /// The checkout to restore into (default: current directory)
        dir: Option<PathBuf>,
    },
    /// Services, units and houses of the running plan
    Status,
    /// Wait until every unit is done or failed
    Wait {
        /// Seconds
        #[arg(long, default_value_t = 1800)]
        timeout: u64,
    },
    /// Set a production's queue cap on the live run: spawn one, then ask for more
    Queue {
        production: String,
        /// At most this many units waiting or running
        queue: u32,
    },
    /// From inside a unit: the objective is complete
    Done {
        #[arg(long, env = "H1_UNIT")]
        unit: String,
    },
    /// From inside a unit: keep a note for whoever continues the job
    Note {
        /// What is done and what is next; nothing prints the notes so far
        text: Vec<String>,
        #[arg(long, env = "H1_UNIT")]
        unit: String,
    },
    /// Standing rules every unit is given, kept by H1
    Rule {
        #[command(subcommand)]
        command: RuleCmd,
    },
    /// Memory held by the daemon and everything it hosts
    Mem,
    /// Search what finished units wrote
    Find {
        /// Words to search for
        #[arg(required = true)]
        text: Vec<String>,
        /// How many results
        #[arg(short = 'k', default_value_t = 5)]
        count: usize,
    },
    /// Host a command in a terminal of this scope's mux
    Run {
        name: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// The hosted terminals
    Ls,
    /// Print a terminal's screen
    Screen { name: String },
    /// Type text into a terminal and press Enter
    Send {
        name: String,
        #[arg(required = true)]
        text: Vec<String>,
        #[arg(long)]
        no_enter: bool,
    },
    /// Press a key: enter, tab, esc, up, down, left, right, c-c, c-d
    Key { name: String, key: String },
    /// Change a terminal's size, such as 120x40
    Resize { name: String, size: String },
    /// Stop one terminal
    Kill { name: String },
    /// Lifecycle events
    Events {
        #[arg(short, long)]
        follow: bool,
    },
    /// Open the live canvas in a browser
    Canvas {
        /// Only print the address
        #[arg(long)]
        print: bool,
        /// List every live run in one window that only looks (starts nothing)
        #[arg(long)]
        all: bool,
    },
    /// Stop everything in this scope, the daemon included; after a crash, end
    /// what it left and keep the run from resuming
    Down,
    /// Stop agent harnesses asking whether they trust a folder
    Trust {
        /// on, off (restores what H1 changed) or status
        #[arg(value_parser = ["on", "off", "status"], default_value = "status")]
        what: String,
    },
    /// Packed logs of finished runs
    Logs {
        #[command(subcommand)]
        command: Option<LogsCmd>,
    },
    /// Past agent sessions in the log store
    Sessions {
        /// Only sessions whose agent, id or folder contains this
        word: Option<String>,
        /// Only this agent, such as claude-code or pi
        #[arg(long)]
        agent: Option<String>,
    },
    /// Restore a past session and reopen it in its agent
    Resume {
        /// The session id, or a unique prefix of 8 or more characters
        id: String,
        /// Restore, then print the folder and command instead of running it
        #[arg(long)]
        print: bool,
    },
    /// One quick count of jobs, memory, CPU and disk
    Tally,
    #[cfg(feature = "usage")]
    /// What is left of each service's limits
    #[command(args_conflicts_with_subcommands = true)]
    Usage {
        #[command(subcommand)]
        command: Option<UsageCmd>,
        #[arg(long)]
        json: bool,
        /// Ask another machine, over ssh
        #[arg(long)]
        host: Option<String>,
    },
    #[cfg(feature = "usage")]
    /// The one process that holds the usage numbers
    Tracker {
        #[command(subcommand)]
        command: TrackerCmd,
    },
    /// Run a command walled off from the rest of this machine
    Bunker {
        /// `check`: try each attack, inside and out
        #[arg(value_parser = ["check"], conflicts_with = "command")]
        action: Option<String>,
        /// The command, after `--`
        #[arg(last = true, required_unless_present = "action")]
        command: Vec<String>,
    },
    /// Install editor support for .bp battle plans
    Editor {
        #[command(subcommand)]
        command: EditorCmd,
    },
    /// Versions snapshotted from this scope, newest first
    Log {
        /// Only this unit, as NAME or NAME/ATTEMPT
        unit: Option<String>,
    },
    /// What happened in this scope, oldest first: saved events and versions
    History {
        /// Only this unit, as NAME or NAME/ATTEMPT
        unit: Option<String>,
    },
    /// A Markdown recap per unit from H1's own records, for the next plan
    Recap {
        /// Only this unit
        unit: Option<String>,
        /// Also write DIR/<unit>.md for every unit that did not end
        /// done, ready for a production with jobs = "DIR"; existing
        /// files are never overwritten
        #[arg(long)]
        jobs: Option<PathBuf>,
    },
    /// What changed between two versions
    Diff { a: String, b: String },
    /// Bring paths back from a version (no paths: the whole scope)
    Restore {
        id: String,
        /// Also remove files added since this version
        #[arg(long)]
        exact: bool,
        #[arg(last = true)]
        paths: Vec<PathBuf>,
    },
    /// Write a version into a new empty folder, as an alternative
    Fork { id: String, dir: PathBuf },
    /// The alternatives forked from this scope
    Forks,
    #[command(hide = true)]
    Daemon,
    #[command(name = bunker::COMMAND, hide = true)]
    Launch {
        policy: String,
        #[arg(last = true)]
        command: Vec<String>,
    },
    #[command(name = "__bunker-probe", hide = true)]
    Probe {
        how: String,
        #[arg(allow_hyphen_values = true)]
        target: String,
    },
}

#[derive(Subcommand)]
enum RuleCmd {
    /// Add a rule
    Add {
        #[arg(required = true)]
        text: Vec<String>,
        /// A command that must pass before any unit counts as done
        #[arg(long)]
        check: Option<String>,
    },
    /// Every rule
    List,
    /// Remove a rule by its number
    Rm { id: u64 },
}

/// Rules are the owner's: a unit reads them and cannot change them.
fn rule(command: RuleCmd) -> Result<(), String> {
    let home = scope::home();
    if !matches!(command, RuleCmd::List) && std::env::var_os("H1_UNIT").is_some() {
        return Err("a unit cannot change standing rules".into());
    }
    let shown = |r: &rules::Rule| match &r.check {
        Some(check) => format!("[{}] {}  (gate: {check})", r.id, r.text),
        None => format!("[{}] {}", r.id, r.text),
    };
    match command {
        RuleCmd::Add { text, check } => {
            let added = rules::add(&home, &text.join(" "), check.as_deref(), &rules::who())?;
            println!("added {}", shown(&added));
        }
        RuleCmd::List => {
            let all = rules::list(&home)?;
            if all.is_empty() {
                println!("no standing rules");
            }
            all.iter().for_each(|r| println!("{}", shown(r)));
        }
        RuleCmd::Rm { id } => {
            let gone = rules::remove(&home, id, &rules::who())?;
            println!("removed {}", shown(&gone));
        }
    }
    Ok(())
}

#[cfg(feature = "usage")]
#[derive(Subcommand)]
enum UsageCmd {
    /// Record one JSON object from stdin
    Report,
    /// Status line hook: read the tool's JSON on stdin, print one line
    Statusline {
        #[arg(value_parser = ["claude", "agy"])]
        kind: String,
        /// Pipe the same JSON into this command and print its output
        #[arg(long)]
        then: Option<String>,
    },
    /// Snapshots kept from status lines, with totals
    Sessions {
        #[arg(long)]
        json: bool,
    },
    /// Receive Claude Code OpenTelemetry (OTLP JSON) on 127.0.0.1
    Listen {
        #[arg(long, default_value_t = 4318)]
        port: u16,
    },
    /// Totals received by `listen`
    Telemetry {
        #[arg(long)]
        json: bool,
    },
    /// Add the status line (and Claude telemetry env) to settings
    Install {
        #[arg(value_parser = ["claude", "agy"])]
        kind: String,
        #[arg(long)]
        settings: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
}

#[cfg(feature = "usage")]
#[derive(Subcommand)]
enum TrackerCmd {
    /// Hold the numbers; other commands start this themselves
    Serve,
    Stop,
}

#[derive(Subcommand)]
enum LogsCmd {
    /// Lines containing text, secrets masked
    Search {
        text: String,
        #[arg(long)]
        run: Option<String>,
    },
    /// List a run's logs, or show one (secrets masked unless --raw)
    Show {
        run: String,
        log: Option<String>,
        #[arg(long)]
        tail: Option<usize>,
        #[arg(long)]
        raw: bool,
    },
    /// Write a run's originals into a folder, never overwriting
    Restore {
        run: String,
        log: Option<String>,
        #[arg(long)]
        to: PathBuf,
    },
    /// Check packed runs against their checksums
    Verify { run: Option<String> },
    /// Delete packed runs
    Rm {
        #[arg(required = true)]
        runs: Vec<String>,
    },
    /// List runs older than an age such as 30d; delete only with --apply
    Prune {
        #[arg(long)]
        older: String,
        #[arg(long)]
        apply: bool,
    },
    /// After each pack, delete runs older than this age, or off
    Keep { value: String },
    /// Pack a folder as one run named after it, leaving the originals
    Import { dir: PathBuf },
}

#[derive(Subcommand)]
enum EnvCmd {
    /// Fail if a required variable, tool or anchor is missing
    Check,
    /// Compare a snapshot with another one, or with the environment now
    Diff { old: PathBuf, new: Option<PathBuf> },
}

#[derive(Subcommand)]
enum EditorCmd {
    /// Install Neovim filetype detection, syntax highlighting and ftplugin
    Nvim {
        /// Target Neovim config folder (default: ${XDG_CONFIG_HOME:-$HOME/.config}/nvim)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Overwrite existing files that differ
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum SecretCmd {
    /// Make the store; gpg asks you for its passphrase
    Init,
    /// Store a value typed at the keyboard, or piped in
    Set { name: String },
    /// The stored names
    Ls,
    /// Delete a stored value
    Rm { name: String },
    /// Keep the passphrase, sealed to this machine, so `h1 up` stops asking
    Keep,
    /// Stop keeping the passphrase; h1 asks each time again
    Forget,
}

fn secret_command(command: SecretCmd) -> Result<(), String> {
    let store = Store::at(&scope::home());
    match command {
        SecretCmd::Init => {
            store.init()?;
            println!(
                "made the secret store; add to it with: h1 secret set NAME; to stop being asked: h1 secret keep"
            );
        }
        SecretCmd::Set { name } => {
            if !secrets::is_name(&name) {
                return Err(format!("`{name}` is not a variable name"));
            }
            if !store.ready() {
                return Err("there is no secret store yet: run `h1 secret init`".into());
            }
            store.set(&name, &secrets::read_value(&name)?)?;
            println!("stored {name}; a plan gets it with secrets = [\"{name}\"]");
        }
        SecretCmd::Ls => {
            for name in store.names() {
                println!("{name}");
            }
        }
        SecretCmd::Rm { name } => {
            if !store.remove(&name)? {
                return Err(format!("{name} is not in the secret store"));
            }
            println!("removed {name}");
        }
        SecretCmd::Keep => {
            if !store.ready() {
                return Err("there is no secret store yet: run `h1 secret init`".into());
            }
            store.keep(&secrets::read_value("passphrase")?)?;
            println!(
                "kept: h1 now opens the store without asking, for any program that runs as you outside the sandbox. Undo with: h1 secret forget"
            );
        }
        SecretCmd::Forget => {
            if store.forget()? {
                println!("forgotten: h1 asks for the passphrase each time again");
            } else {
                println!("the passphrase was not kept");
            }
        }
    }
    Ok(())
}

/// Read what the plan lists from the store. gpg asks for the passphrase.
fn unlock(plan: &mut Plan) -> Result<(), String> {
    if plan.locked.is_empty() {
        return Ok(());
    }
    // A unit must not be able to raise a passphrase prompt of its own.
    if std::env::var_os("H1_UNIT").is_some() {
        return Err("a unit cannot open the secret store".into());
    }
    eprintln!(
        "h1: {} asks for {} from your secret store",
        plan.file.display(),
        plan.locked.join(", ")
    );
    let values = Store::at(&scope::home()).open(&plan.locked, true)?;
    plan.unlock(values);
    Ok(())
}

fn print_found(found: &[env::Found], all: bool) -> Result<(), String> {
    if found.is_empty() {
        return Err("no command matches".into());
    }
    let most = if all { found.len() } else { 40 };
    let mut out = std::io::stdout().lock();
    for f in found.iter().take(most) {
        let line = format!("{:<24} {}  {}", f.name, f.path.display(), f.about);
        if writeln!(out, "{}", line.trim_end()).is_err() {
            return Ok(());
        }
    }
    if found.len() > most {
        let _ = writeln!(out, "{} more; --all shows them", found.len() - most);
    }
    Ok(())
}

fn here() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn pair(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| "use name=value".into())
}

fn build(scope: &Path, file: &Path, vars: Vec<(String, String)>) -> Result<Plan, String> {
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let built = plan::build(plan::Input {
        file: &file,
        text: &text,
        scope,
        process: &process_vars(),
        vars: &vars.into_iter().collect(),
        probe: true,
    });
    match built {
        Ok((plan, _)) => Ok(plan),
        Err(problems) => Err(format!(
            "the plan does not build:\n  {}",
            problems.join("\n  ")
        )),
    }
}

fn check_text(c: &Check) -> String {
    match c {
        Check::None => "stays up".into(),
        Check::Tcp(p) => format!("tcp:{p}"),
        Check::Http(u) => u.clone(),
        Check::Cmd(s) => format!("cmd:{s}"),
        Check::Log(s) => format!("log:{s}"),
        Check::File(p) => format!("file:{}", p.display()),
    }
}

fn print_plan(plan: &Plan) {
    println!(
        "BUILD  {}  ({} variables)",
        plan.file.display(),
        plan.env.len()
    );
    for h in &plan.houses {
        let command = if h.acp.is_empty() {
            h.run.join(" ")
        } else {
            format!("acp {}  ({} sessions)", h.acp.join(" "), h.sessions)
        };
        println!("house      {:<12} {} slots   {}", h.name, h.slots, command);
        let mut env = plan.env_for(&h.secrets);
        env.extend(h.env.clone());
        let argv = if h.acp.is_empty() { &h.run } else { &h.acp };
        let kind = if !h.bare {
            signin::Kind::Own("bare = false")
        } else if !h.acp.is_empty() {
            signin::Kind::Own("an acp house")
        } else {
            signin::plan(argv, &env)
        };
        let boxed = sandbox::wanted(h, &kind).and_then(|()| {
            let policy = bunker::Policy::for_workdir(&plan.scope)?;
            sandbox::usable(&policy, &plan.scope)
        });
        match boxed {
            Ok(()) => println!("      sandbox: yes"),
            Err(why) => println!("      sandbox: no ({why})"),
        }
        match kind {
            signin::Kind::Private => println!("      sign-in: private"),
            signin::Kind::Own(reason) => {
                println!("      sign-in: yours, shared ({reason})")
            }
        }
        print_secrets(&h.secrets, &plan.locked);
    }
    for m in &plan.mcps {
        println!("mcp        {:<12} {}", m.name, m.run.join(" "));
        print_secrets(&m.secrets, &plan.locked);
    }
    for (step, p) in plan.productions.iter().enumerate() {
        let after = if p.after.is_empty() {
            String::new()
        } else {
            format!("  after {}", p.after.join(", "))
        };
        match &p.kind {
            Kind::Service(s) => println!(
                "{:>2}. service {:<12} health {}  restart {}{after}\n      {}",
                step + 1,
                p.name,
                check_text(&s.health),
                s.restart,
                s.run.join(" ")
            ),
            Kind::Agent(a) => println!(
                "{:>2}. units   {:<12} x{}  houses {}  stall {}s  respawn {}  done {}{}{after}",
                step + 1,
                p.name,
                a.units,
                a.houses.join(" > "),
                a.stall_s,
                a.respawn,
                a.done.as_ref().map_or("h1 done".into(), check_text),
                a.budget.map_or(String::new(), |b| format!("  budget {b}")),
            ),
        }
        print_secrets(&p.secrets, &plan.locked);
    }
    if !plan.withheld.is_empty() {
        println!("withheld from all: {}", plan.withheld.join(", "));
    }
}

/// Names only, never values.
fn print_secrets(names: &[String], stored: &[String]) {
    if !names.is_empty() {
        let shown: Vec<String> = names
            .iter()
            .map(|n| match stored.contains(n) {
                true => format!("{n} (store)"),
                false => n.clone(),
            })
            .collect();
        println!("      secrets: {}", shown.join(", "));
    }
}

fn print_status(run: &Value) {
    println!("PLAN {}", run["file"].as_str().unwrap_or(""));
    println!("\nSERVICE        STATE        RESTARTS  NOTE");
    for s in run["services"].as_array().into_iter().flatten() {
        println!(
            "{:<14} {:<12} {:>8}  {}",
            s["name"].as_str().unwrap_or(""),
            s["state"].as_str().unwrap_or(""),
            s["restarts"],
            s["note"].as_str().unwrap_or("")
        );
    }
    let units = run["units"].as_array().cloned().unwrap_or_default();
    if units.is_empty() {
        return;
    }
    println!("\nUNIT           STATE      HOUSE        TRY  TOKENS  NOTE");
    for u in &units {
        println!(
            "{:<14} {:<10} {:<12} {:>3}  {:>6}  {}",
            u["name"].as_str().unwrap_or(""),
            u["state"].as_str().unwrap_or(""),
            u["house"].as_str().unwrap_or(""),
            u["attempt"],
            u["tokens"].as_u64().map_or("-".into(), |t| t.to_string()),
            u["note"].as_str().unwrap_or("")
        );
    }
    println!("\nHOUSE          BUSY/SLOTS");
    for h in run["houses"].as_array().into_iter().flatten() {
        println!(
            "{:<14} {}/{}{}",
            h["name"].as_str().unwrap_or(""),
            h["busy"],
            h["slots"],
            if h["down"] == true { "  down" } else { "" }
        );
    }
}

fn process_vars() -> Vars {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn resolve(scope: &Path) -> Result<Resolved, String> {
    let spec = env::Spec::for_scope(scope)?;
    Ok(env::resolve(env::Request {
        scope,
        process: &process_vars(),
        spec: &spec,
        probe: true,
    }))
}

fn snapshot(file: &Path) -> Result<Resolved, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: not a snapshot: {e}", file.display()))
}

/// This user's key for the secret tags in snapshots, made on first use.
fn key() -> Result<Vec<u8>, String> {
    let file = scope::home().join("diff.key");
    if let Ok(key) = std::fs::read(&file)
        && key.len() == 32
    {
        return Ok(key);
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| e.to_string())?;
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(scope::home())?;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&file)?
            .write_all(&key)
    };
    write().map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(key.to_vec())
}

fn print_env(r: &Resolved, declared: bool) {
    println!("scope  {}\nhost   {} ({})", r.scope, r.host, r.os);
    println!("\nVARIABLES");
    for (name, v) in r.masked().vars {
        if declared && v.source == "process" {
            continue;
        }
        let mut value = v.value.replace('\n', "\\n");
        if value.chars().count() > 90 {
            value = value.chars().take(87).collect::<String>() + "...";
        }
        println!("  {name}={value}  [{}]", v.source);
    }
    println!("\nTOOLS");
    for (name, t) in &r.tools {
        match &t.path {
            Some(p) => println!("  {name:<10} {:<34} {p}", t.version),
            None if t.declared => println!("  {name:<10} MISSING (declared)"),
            None => println!("  {name:<10} -"),
        }
    }
    println!("\nANCHORS");
    for (account, status) in &r.anchors {
        println!("  {status:<6} {account}");
    }
    if r.anchors.is_empty() {
        println!("  none");
    }
}

/// Pack finished runs still waiting, then hand `command` back.
fn packed<T>(command: T) -> T {
    if std::env::var_os("H1_UNIT").is_none() {
        logs::pack_pending();
    }
    command
}

fn client(scope: &Path) -> Result<Client, String> {
    if let Some(c) = Client::find(scope) {
        return Ok(c);
    }
    // A plan that was up when its daemon died comes back with the next one.
    let state = scope::state_dir(scope);
    if daemon::resumable(&state) {
        eprintln!("h1: the daemon had died; starting it again and resuming");
        return Client::start(scope);
    }
    let mut said = format!("nothing is running in {}", scope.display());
    if daemon::record_lost(&state) {
        said.push_str("; its state record is damaged and cannot be read: h1 doctor");
    }
    Err(said)
}

fn state(c: &Client, since: u64) -> Result<Value, String> {
    c.call("state", json!({ "since": since }))
}

/// What to say when the daemon has no run: why, if one could not resume.
fn nothing_up(state: &Value) -> String {
    let stuck = &state["stuck"];
    match stuck["file"].as_str() {
        Some(file) => format!(
            "no plan is up: the recorded run of {file} could not resume: {}\n\
             its done units are kept; remove the cause, then: h1 up {file}",
            stuck["why"].as_str().unwrap_or("")
        ),
        None => "no plan is up; `h1 ls` lists terminals".into(),
    }
}

fn print_panes(state: &Value) {
    println!(
        "{:<22} {:<10} {:<12} {:>6} {:>7}  NOTE",
        "NAME", "KIND", "HOUSE", "AGE", "QUIET"
    );
    for p in state["panes"].as_array().into_iter().flatten() {
        let status = match p["exit"].as_i64() {
            None => String::new(),
            Some(c) => format!("exit {c} "),
        };
        println!(
            "{:<22} {:<10} {:<12} {:>5}s {:>6}s  {status}{}",
            p["name"].as_str().unwrap_or(""),
            p["tag"]["kind"].as_str().unwrap_or(""),
            p["tag"]["house"].as_str().unwrap_or(""),
            p["age"],
            p["quiet"],
            p["note"].as_str().unwrap_or(""),
        );
    }
}

fn open_browser(url: &str) -> Result<(), String> {
    let mut cmd = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/c", "start", ""]);
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    cmd.arg(url)
        .spawn()
        .map(drop)
        .map_err(|e| format!("cannot open a browser ({e}); use: {url}"))
}

const NVIM_FILES: &[(&str, &str)] = &[
    (
        "ftdetect/bp.lua",
        include_str!("../editors/nvim/ftdetect/bp.lua"),
    ),
    (
        "syntax/battleplan.vim",
        include_str!("../editors/nvim/syntax/battleplan.vim"),
    ),
    (
        "ftplugin/battleplan.vim",
        include_str!("../editors/nvim/ftplugin/battleplan.vim"),
    ),
];

fn default_nvim_dir() -> Result<PathBuf, String> {
    let var = |n: &str| {
        std::env::var_os(n)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("XDG_CONFIG_HOME")
        .or_else(|| var("HOME").map(|h| h.join(".config")))
        .map(|d| d.join("nvim"))
        .ok_or_else(|| "set --dir, XDG_CONFIG_HOME or HOME".to_string())
}

fn install_nvim(dir: Option<PathBuf>, force: bool) -> Result<(), String> {
    let dir = match dir {
        Some(d) => d,
        None => default_nvim_dir()?,
    };
    for (rel, content) in NVIM_FILES {
        let path = dir.join(rel);
        let status = match std::fs::read(&path) {
            Ok(existing) if existing == content.as_bytes() => "unchanged",
            Ok(_) if !force => "kept",
            Ok(_) => {
                std::fs::write(&path, content).map_err(|e| format!("{}: {e}", path.display()))?;
                "written"
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                std::fs::write(&path, content).map_err(|e| format!("{}: {e}", path.display()))?;
                "written"
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        println!("{status:<9}  {}", path.display());
    }
    Ok(())
}

/// The unit filter `h1 log` and `h1 history` share: NAME or NAME/ATTEMPT,
/// no unit keeps everything, attempt 0 keeps every attempt.
fn unit_filter(unit: Option<&str>) -> Who {
    match unit {
        None => Who::new("", 0),
        Some(unit) => match unit.rsplit_once('/') {
            Some((name, attempt)) if attempt.parse::<u32>().is_ok() => {
                Who::new(name, attempt.parse().unwrap())
            }
            _ => Who::new(unit, 0),
        },
    }
}

fn version_store(scope: &Path) -> Result<GitVersions, String> {
    // A damaged h1.bp must not keep anyone from the version that mends it.
    let spec = env::Spec::for_scope(scope).unwrap_or_else(|e| {
        eprintln!("h1: {e}; going on without its env block");
        Default::default()
    });
    let resolved = env::resolve(env::Request {
        scope,
        process: &process_vars(),
        spec: &spec,
        probe: false,
    });
    GitVersions::open_for(scope, resolved.secret_values())
}

fn version_time(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        tod / 3600,
        tod % 3600 / 60,
        tod % 60
    )
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let scope = scope::find(&here());
    match cli.command {
        Cmd::Init { dir, write } => {
            let dir = dir.unwrap_or_else(here);
            let out = h1::init::cmd_init(&dir, write)?;
            println!("{out}");
        }
        Cmd::Doctor { dir } => {
            if !h1::doctor::run(dir.as_deref())? {
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Env {
            command: None,
            declared,
            json,
        } => {
            let r = resolve(&scope)?;
            if json {
                let text = serde_json::to_string_pretty(&r.snapshot(&key()?))
                    .map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                print_env(&r, declared);
            }
        }
        Cmd::Env {
            command: Some(EnvCmd::Check),
            ..
        } => {
            let r = resolve(&scope)?;
            for p in &r.problems {
                println!("MISSING  {p}");
            }
            if !r.problems.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
            println!(
                "ok  {} variables, {} tools found, {} anchors  ({})",
                r.vars.len(),
                r.tools.values().filter(|t| t.path.is_some()).count(),
                r.anchors.len(),
                r.scope
            );
        }
        Cmd::Env {
            command: Some(EnvCmd::Diff { old, new }),
            ..
        } => {
            let old = snapshot(&old)?;
            let new = match new {
                Some(f) => snapshot(&f)?,
                None => resolve(&scope)?.snapshot(&key()?),
            };
            let lines = env::diff(&old, &new);
            for l in &lines {
                println!("{l}");
            }
            if lines.is_empty() {
                println!("no difference");
            }
        }
        Cmd::Plan { file, vars } => print_plan(&build(&scope, &file, vars)?),
        Cmd::Tools { word, all } => {
            let spec = env::Spec::for_scope(&scope)?;
            let env = env::resolve(env::Request {
                scope: &scope,
                process: &process_vars(),
                spec: &spec,
                probe: false,
            })
            .child_env();
            match word {
                Some(word) => print_found(&env::search(&word, &env), all)?,
                None => {
                    let path = env.get("PATH").map(String::as_str).unwrap_or("");
                    let mut out = std::io::stdout().lock();
                    for name in env::commands(path).keys() {
                        // A reader that stops early, such as `head`, is no error.
                        if writeln!(out, "{name}").is_err() {
                            break;
                        }
                    }
                }
            }
        }
        Cmd::Secret { command } => {
            if std::env::var_os("H1_UNIT").is_some() {
                return Err("the secret store is not for units".into());
            }
            secret_command(command)?;
        }
        Cmd::Log { unit } => {
            let filter = unit_filter(unit.as_deref());
            let versions = version_store(&scope)?.log(&filter)?;
            if versions.is_empty() {
                println!("no versions yet");
            }
            for version in versions {
                println!(
                    "{}  {}  {}/{}  {}",
                    version.id,
                    version_time(version.time),
                    version.who.unit,
                    version.who.attempt,
                    version.why
                );
            }
        }
        Cmd::History { unit } => {
            // No daemon needed: the saved events on disk and the version
            // store are both read directly.
            let filter = unit_filter(unit.as_deref());
            let versions = version_store(&scope)?.log(&filter)?;
            let events = outbox::recover(&scope::state_dir(&scope).join("events")).events;
            let entries = history::merge(&events, &versions, &filter);
            if entries.is_empty() {
                println!("no history yet");
            }
            for entry in entries {
                println!(
                    "{}  {}",
                    version_time(entry.at_ms.div_euclid(1000)),
                    entry.text
                );
            }
            println!("get a state back with: h1 restore <ID>  (or h1 fork <ID> <DIR>)");
        }
        Cmd::Recap { unit, jobs } => {
            // No daemon needed: the saved events on disk and the version
            // store are both read directly, as for History.
            let name = unit
                .as_deref()
                .map(|unit| unit.split('/').next().unwrap_or(unit))
                .unwrap_or("");
            let filter = Who::new(name, 0);
            let versions = version_store(&scope)?.log(&filter)?;
            let events = outbox::recover(&scope::state_dir(&scope).join("events")).events;
            print!("{}", recap::recap(&events, &versions, &filter));
            if let Some(dir) = jobs {
                let files = recap::write_jobs(&dir, &events, &versions, &filter)?;
                for path in &files.written {
                    println!("wrote {}", path.display());
                }
                for path in &files.skipped {
                    println!("skipped {} (already exists)", path.display());
                }
            }
        }
        Cmd::Diff { a, b } => {
            let diff = version_store(&scope)?.diff(&VersionId(a), &VersionId(b))?;
            if diff.is_empty() {
                println!("no difference");
            } else {
                print!("{diff}");
            }
        }
        Cmd::Restore { id, exact, paths } => {
            if std::env::var_os("H1_UNIT").is_some() {
                return Err("restore is not allowed from a unit".into());
            }
            if exact && !paths.is_empty() {
                return Err("--exact cannot be used with named paths".into());
            }
            let paths: Vec<PathBuf> = paths
                .iter()
                .map(|path| std::path::absolute(path).map_err(|e| e.to_string()))
                .collect::<Result<_, _>>()?;
            let store = version_store(&scope)?;
            let id = VersionId(id);
            store.check(&id, &paths)?;
            // What is here now, so that a restore can be undone.
            let before =
                store.snapshot(&Who::shared(), h1::versions::Paths::All, "before restore")?;
            if exact {
                let removed = store.restore_exact(&id, &before)?;
                println!("restored from {id}");
                println!("what was here is version {before}");
                for path in &removed {
                    println!("removed {path}");
                }
            } else {
                store.restore(&id, &paths)?;
                println!("restored from {id}");
                println!("what was here is version {before}");
                if paths.is_empty() {
                    let left = store.added(&id, &before)?;
                    if !left.is_empty() {
                        println!("newer files left in place (name them to remove them):");
                        // Whole paths, quoted for a shell: the names are relative
                        // to the scope, which need not be the current folder.
                        let quoted: Vec<String> = left
                            .iter()
                            .map(|p| store.scope().join(p).display().to_string())
                            .map(|p| format!("'{}'", p.replace('\'', r"'\''")))
                            .collect();
                        println!("  h1 restore {id} -- {}", quoted.join(" "));
                    }
                }
            }
        }
        Cmd::Fork { id, dir } => {
            if std::env::var_os("H1_UNIT").is_some() {
                return Err("fork is not allowed from a unit".into());
            }
            let fork = version_store(&scope)?.fork(&VersionId(id), &dir)?;
            println!("forked {} into {}", fork.origin, fork.dir.display());
        }
        Cmd::Forks => {
            let forks = version_store(&scope)?.forks();
            if forks.is_empty() {
                println!("no forks yet");
            }
            for fork in forks {
                println!(
                    "{}  from {}  latest {}",
                    fork.dir.display(),
                    fork.origin,
                    fork.latest
                );
            }
        }
        Cmd::Up { file, vars } => {
            let mut plan = build(&scope, &file, vars)?;
            unlock(&mut plan)?;
            let body = serde_json::to_value(&plan).map_err(|e| e.to_string())?;
            let reply = Client::start(&scope)?.call("up", body)?;
            if reply["resumed"] == true {
                println!(
                    "already up: resumed from the record, done units are not run again (h1 status)"
                );
                return Ok(ExitCode::SUCCESS);
            }
            println!(
                "{} productions starting; watch with: h1 status  |  h1 canvas",
                plan.productions.len()
            );
            let kept: Vec<&str> = reply["kept"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if !kept.is_empty() {
                println!(
                    "done before, not run again: {} (h1 down, then h1 up, runs everything)",
                    kept.join(", ")
                );
            }
        }
        Cmd::Pack { out, dirty } => {
            h1::transfer::pack(&scope, out.as_deref(), dirty)?.print();
        }
        Cmd::Unpack { file, dir } => {
            let dir = dir.unwrap_or_else(here);
            h1::transfer::unpack(&file, &dir)?.print();
        }
        Cmd::Status => {
            let s = state(&client(&scope)?, 0)?;
            match s["run"].is_null() {
                true => println!("{}", nothing_up(&s)),
                false => print_status(&s["run"]),
            }
        }
        Cmd::Wait { timeout } => {
            let c = client(&scope)?;
            let end = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                let s = state(&c, 0)?;
                let run = &s["run"];
                if run.is_null() {
                    return Err(nothing_up(&s));
                }
                let units = run["units"].as_array().cloned().unwrap_or_default();
                let failed_service = run["services"]
                    .as_array()
                    .is_some_and(|l| l.iter().any(|s| s["state"] == "failed"));
                if run["finished"] == true || failed_service {
                    print_status(run);
                    let ok = !failed_service && units.iter().all(|u| u["state"] == "done");
                    return Ok(if ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    });
                }
                if std::time::Instant::now() > end {
                    return Err(format!("not finished after {timeout}s"));
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        Cmd::Queue { production, queue } => {
            let body = json!({ "production": production, "queue": queue });
            let reply = client(&scope)?.call("queue", body)?;
            println!("{}", reply["text"].as_str().unwrap_or(""));
        }
        Cmd::Done { unit } => {
            let reply = client(&scope)?.call("done", json!({ "unit": unit }))?;
            println!("{}", reply["text"].as_str().unwrap_or(""));
        }
        Cmd::Rule { command } => rule(command)?,
        Cmd::Note { text, unit } => {
            let body = json!({ "unit": unit, "text": text.join(" ") });
            let reply = client(&scope)?.call("note", body)?;
            println!("{}", reply["text"].as_str().unwrap_or(""));
        }
        Cmd::Find { text, count } => {
            if !recall::ENABLED {
                return Err(recall::OFF.into());
            }
            let text = text.join(" ");
            let reply = client(&scope)?.call("find", json!({ "text": text, "k": count }))?;
            let found = reply["found"].as_array().cloned().unwrap_or_default();
            if found.is_empty() {
                println!("nothing found");
            }
            for hit in &found {
                let score = hit["score"].as_f64().unwrap_or(0.0);
                let unit = hit["unit"].as_str().unwrap_or("");
                match unit.split_once('@') {
                    Some((unit, id)) => {
                        println!("{score:.2}  {unit}  version {id}  (h1 restore {id})");
                    }
                    None => println!("{score:.2}  {unit}"),
                }
                for line in hit["text"].as_str().unwrap_or("").lines() {
                    println!("    {line}");
                }
            }
        }
        Cmd::Mem => {
            let m = client(&scope)?.call("mem", json!({}))?;
            let mib = |v: &Value| v.as_u64().unwrap_or(0) as f64 / 1024.0;
            println!("{:<10} {:>5} {:>12}", "KIND", "COUNT", "MiB (PSS)");
            println!("{:<10} {:>5} {:>12.1}", "daemon", 1, mib(&m["daemon_kib"]));
            for k in m["kinds"].as_array().into_iter().flatten() {
                println!(
                    "{:<10} {:>5} {:>12.1}",
                    k["kind"].as_str().unwrap_or(""),
                    k["count"],
                    mib(&k["kib"])
                );
            }
            println!("{:<16} {:>12.1}", "TOTAL", mib(&m["total_kib"]));
        }
        // A daemon that stopped by itself leaves its last run to be packed.
        Cmd::Logs { command } => match packed(command) {
            None => {
                for run in logs::list()? {
                    println!(
                        "{}  {}  {}  {}  {}",
                        run.date, run.run, run.logs, run.original, run.packed
                    );
                }
            }
            Some(LogsCmd::Search { text, run }) => {
                for line in logs::search(&text, run.as_deref())? {
                    println!("{line}");
                }
            }
            Some(LogsCmd::Show {
                run,
                log,
                tail,
                raw,
            }) => {
                use std::io::Write as _;
                let bytes = logs::show(&run, log.as_deref(), tail, raw)?;
                std::io::stdout()
                    .write_all(&bytes)
                    .map_err(|e| e.to_string())?;
            }
            Some(LogsCmd::Restore { run, log, to }) => {
                for name in logs::restore(&run, log.as_deref(), &to)? {
                    println!("{name}");
                }
            }
            Some(LogsCmd::Verify { run }) => {
                for line in logs::verify_runs(run.as_deref())? {
                    println!("{line}");
                }
            }
            Some(LogsCmd::Rm { runs }) => {
                for name in logs::remove(&runs)? {
                    println!("{name}");
                }
            }
            Some(LogsCmd::Prune { older, apply }) => {
                for name in logs::prune(&older, apply)? {
                    println!("{name}");
                }
            }
            Some(LogsCmd::Keep { value }) => println!("{}", logs::keep(&value)?),
            Some(LogsCmd::Import { dir }) => println!("{}", logs::import(&dir)?),
        },
        Cmd::Sessions { word, agent } => {
            for line in sessions::list(word.as_deref(), agent.as_deref())? {
                println!("{line}");
            }
        }
        Cmd::Resume { id, print } => {
            if let Some(out) = sessions::resume(&id, print)? {
                println!("{out}");
            }
        }
        Cmd::Run { name, cwd, command } => {
            let spec = env::Spec::for_scope(&scope)?;
            let env = env::resolve(env::Request {
                scope: &scope,
                process: &process_vars(),
                spec: &spec,
                probe: false,
            });
            let spawn = SpawnSpec {
                name: name.clone(),
                argv: command,
                cwd: cwd.unwrap_or_else(here),
                env: env.child_env(),
                cols: 100,
                rows: 30,
                tag: Tag {
                    kind: "shell".into(),
                    ..Tag::default()
                },
            };
            let body = serde_json::to_value(spawn).map_err(|e| e.to_string())?;
            Client::start(&scope)?.call("run", body)?;
            println!("{name} is running; see it with: h1 screen {name}  |  h1 canvas");
        }
        Cmd::Ls => print_panes(&state(&client(&scope)?, 0)?),
        Cmd::Screen { name } => {
            let reply = client(&scope)?.call("screen", json!({ "name": name }))?;
            println!("{}", reply["text"].as_str().unwrap_or(""));
        }
        Cmd::Resize { name, size } => {
            let (cols, rows) = size
                .split_once('x')
                .and_then(|(c, r)| Some((c.parse::<u16>().ok()?, r.parse::<u16>().ok()?)))
                .ok_or_else(|| format!("{size}: a size is COLSxROWS"))?;
            let body = json!({ "name": name, "cols": cols, "rows": rows });
            client(&scope)?.call("resize", body)?;
        }
        Cmd::Send {
            name,
            text,
            no_enter,
        } => {
            let body = json!({ "name": name, "text": text.join(" "), "enter": !no_enter });
            client(&scope)?.call("send", body)?;
        }
        Cmd::Key { name, key } => {
            client(&scope)?.call("key", json!({ "name": name, "key": key }))?;
        }
        Cmd::Kill { name } => {
            client(&scope)?.call("kill", json!({ "name": name }))?;
        }
        Cmd::Events { follow } => {
            fn print_events(events: &serde_json::Value) -> Option<u64> {
                let mut last = None;
                for e in events.as_array().into_iter().flatten() {
                    last = e["seq"].as_u64().or(last);
                    let at = e["at_ms"].as_u64().unwrap_or(0) / 1000 % 86400;
                    println!(
                        "{:02}:{:02}:{:02}Z {:<10} {:<22} {}",
                        at / 3600,
                        at / 60 % 60,
                        at % 60,
                        e["kind"].as_str().unwrap_or(""),
                        e["pane"].as_str().unwrap_or(""),
                        e["detail"].as_str().unwrap_or("")
                    );
                }
                last
            }
            let c = client(&scope)?;
            let s = state(&c, 0)?;
            let mut since = print_events(&s["events"]).unwrap_or(0);
            if follow {
                loop {
                    let page = c.call(&format!("follow?since={since}"), json!({}))?;
                    if page["truncated"].as_bool().unwrap_or(false) {
                        println!("-- some events were missed --");
                    }
                    print_events(&page["events"]);
                    since = page["last"].as_u64().unwrap_or(since);
                }
            }
        }
        Cmd::Canvas { print, all: true } => h1::hub::serve(print, &open_browser)?,
        Cmd::Canvas { print, all: false } => {
            let c = Client::start(&scope)?;
            let url = format!("http://127.0.0.1:{}/#t={}", c.info.port, c.info.token);
            if print {
                println!("{url}");
            } else {
                open_browser(&url)?;
                println!("canvas opened for {}", scope.display());
            }
        }
        Cmd::Down => match Client::find(&scope) {
            Some(c) => {
                c.down()?;
                println!("stopped {}", scope.display());
            }
            None => {
                let said = daemon::tidy(&scope)?;
                println!("nothing is running in {}", scope.display());
                for line in said {
                    println!("{line}");
                }
            }
        },
        Cmd::Trust { what } => {
            if what != "status" && std::env::var_os("H1_UNIT").is_some() {
                return Err("trust is for the owner to change, not a unit".into());
            }
            let env = h1::env::Vars::new();
            let lines = match what.as_str() {
                "on" => h1::trust::turn_on(&env, &scope)?,
                "off" => h1::trust::turn_off(&env)?,
                _ => vec![format!(
                    "trust is {} ({})",
                    if h1::trust::enabled(&env) {
                        "on"
                    } else {
                        "off"
                    },
                    h1::trust::config_path(&env).display()
                )],
            };
            for line in lines {
                println!("{line}");
            }
        }
        Cmd::Daemon => daemon::serve(scope)?,
        Cmd::Tally => print!("{}", tally::report(&scope::home())),
        #[cfg(feature = "usage")]
        Cmd::Usage {
            command: Some(UsageCmd::Statusline { kind, then }),
            ..
        } => usage::statusline(&scope::home(), &kind, then.as_deref()),
        #[cfg(feature = "usage")]
        Cmd::Usage { .. } | Cmd::Tracker { .. } if std::env::var_os("H1_UNIT").is_some() => {
            return Err("usage numbers are not for units".into());
        }
        #[cfg(feature = "usage")]
        Cmd::Usage {
            command: Some(UsageCmd::Report),
            ..
        } => {
            let mut text = String::new();
            std::io::stdin()
                .take(tracker::MAX_REQUEST + 1)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            if text.len() as u64 > tracker::MAX_REQUEST {
                return Err("stdin: the record is too large".into());
            }
            let record: Value = serde_json::from_str(&text).map_err(|e| format!("stdin: {e}"))?;
            tracker::ask(&scope::home(), &json!({ "op": "report", "record": record }))?;
        }
        #[cfg(feature = "usage")]
        Cmd::Usage {
            command: Some(UsageCmd::Sessions { json }),
            ..
        } => {
            if json {
                println!("{}", usage::sessions_json(&scope::home()));
            } else {
                print!("{}", usage::sessions_text(&scope::home()));
            }
        }
        #[cfg(feature = "usage")]
        Cmd::Usage {
            command: Some(UsageCmd::Listen { port }),
            ..
        } => usage::listen(&scope::home(), port)?,
        #[cfg(feature = "usage")]
        Cmd::Usage {
            command: Some(UsageCmd::Telemetry { json }),
            ..
        } => {
            if json {
                let text = serde_json::to_string_pretty(&usage::load_telemetry(&scope::home()))
                    .map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                print!("{}", usage::telemetry_text(&scope::home()));
            }
        }
        #[cfg(feature = "usage")]
        Cmd::Usage {
            command:
                Some(UsageCmd::Install {
                    kind,
                    settings,
                    dry_run,
                }),
            ..
        } => {
            print!("{}", usage::install(&kind, settings.as_deref(), dry_run)?)
        }
        #[cfg(feature = "usage")]
        Cmd::Usage { json, host, .. } => {
            let records = match host {
                Some(host) => tracker::remote(&host)?,
                None => {
                    let mut reply = tracker::ask(&scope::home(), &json!({ "op": "list" }))?;
                    serde_json::from_value(reply["records"].take()).map_err(|e| e.to_string())?
                }
            };
            if json {
                let text = serde_json::to_string_pretty(&records).map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                print!("{}", tracker::table(&records, tracker::now()));
            }
        }
        #[cfg(feature = "usage")]
        Cmd::Tracker {
            command: TrackerCmd::Serve,
        } => tracker::serve(&scope::home())?,
        #[cfg(feature = "usage")]
        Cmd::Tracker {
            command: TrackerCmd::Stop,
        } => {
            if tracker::stop(&scope::home())? {
                println!("stopped the tracker");
            } else {
                println!("no tracker is running");
            }
        }
        Cmd::Bunker {
            action: Some(_), ..
        } => return bunker::check(&scope::home()),
        Cmd::Bunker { command, .. } => {
            return bunker::launch(&bunker::Policy::for_workdir(&here())?, &command);
        }
        Cmd::Editor { .. } if std::env::var_os("H1_UNIT").is_some() => {
            return Err("editor setup is not for units".into());
        }
        Cmd::Editor {
            command: EditorCmd::Nvim { dir, force },
        } => install_nvim(dir, force)?,
        Cmd::Launch { policy, command } => {
            let policy = serde_json::from_str(&policy).map_err(|e| format!("bunker: {e}"))?;
            return bunker::launch(&policy, &command);
        }
        Cmd::Probe { how, target } => println!("{}", bunker::probe(&how, &target)?),
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("h1: {e}");
            ExitCode::FAILURE
        }
    }
}
