use clap::{Parser, Subcommand};
use h1::env::{self, Resolved, Vars};
use h1::scope;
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
