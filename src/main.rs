use clap::{Parser, Subcommand};
use h1::client::Client;
use h1::env::{self, Resolved, Vars};
use h1::mux::{SpawnSpec, Tag};
use h1::{daemon, scope};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "h1", version, about = "Environment, terminals, services and agents for one scope")]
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
    },
    /// Stop everything in this scope, the daemon included
    Down,
    #[command(hide = true)]
    Daemon,
}

#[derive(Subcommand)]
enum EnvCmd {
    /// Fail if a required variable, tool or anchor is missing
    Check,
    /// Compare a snapshot with another one, or with the environment now
    Diff { old: PathBuf, new: Option<PathBuf> },
}

fn here() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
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

fn client(scope: &Path) -> Result<Client, String> {
    Client::find(scope).ok_or_else(|| format!("nothing is running in {}", scope.display()))
}

fn state(c: &Client, since: u64) -> Result<Value, String> {
    c.call("state", json!({ "since": since }))
}

fn print_panes(state: &Value) {
    println!("{:<22} {:<10} {:<12} {:>6} {:>7}  NOTE", "NAME", "KIND", "HOUSE", "AGE", "QUIET");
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

fn run(cli: Cli) -> Result<ExitCode, String> {
    let scope = scope::find(&here());
    match cli.command {
        Cmd::Env {
            command: None,
            declared,
            json,
        } => {
            let r = resolve(&scope)?;
            if json {
                let text = serde_json::to_string_pretty(&r.masked()).map_err(|e| e.to_string())?;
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
                None => resolve(&scope)?,
            };
            let lines = env::diff(&old, &new);
            for l in &lines {
                println!("{l}");
            }
            if lines.is_empty() {
                println!("no difference");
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
            let c = client(&scope)?;
            let mut since = 0;
            loop {
                let s = state(&c, since)?;
                for e in s["events"].as_array().into_iter().flatten() {
                    since = e["seq"].as_u64().unwrap_or(since);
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
                if !follow {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        Cmd::Canvas { print } => {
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
                c.call("down", json!({}))?;
                println!("stopping {}", scope.display());
            }
            None => println!("nothing is running in {}", scope.display()),
        },
        Cmd::Daemon => daemon::serve(scope)?,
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
