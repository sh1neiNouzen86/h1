//! h1-lib: the skill library as its own binary, until `h1 lib` is wired in.
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[path = "../library.rs"]
mod library;

/// What library.rs expects from the crate; `account` is private there.
mod env {
    pub fn is_secret(name: &str, value: &str) -> bool {
        h1::env::is_secret(name, value)
    }

    /// This user's home and shell, for a caller that has neither set.
    pub fn account() -> (String, String) {
        #[cfg(unix)]
        // SAFETY: getpwuid returns a pointer to static storage or null; the
        // strings are copied out at once.
        unsafe {
            let p = libc::getpwuid(libc::getuid());
            if !p.is_null() {
                let text = |s: *const libc::c_char| {
                    std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned()
                };
                return (text((*p).pw_dir), text((*p).pw_shell));
            }
        }
        (String::new(), "/bin/sh".into())
    }
}

use library::Library;

#[derive(Parser)]
#[command(
    name = "h1-lib",
    about = "Agent files kept exact in one shared library"
)]
struct Cli {
    #[command(subcommand)]
    command: LibCmd,
}

#[derive(Subcommand)]
enum LibCmd {
    /// Copy agent files into the library; originals stay put
    Import {
        paths: Vec<PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    /// What the library holds
    Ls {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        agent: Option<String>,
    },
    /// One record: where it came from, its files, and its text
    Show { name: String },
    /// One record's versions
    Log { name: String },
    /// Write exact files back: NAME DIR, or --all DIR
    Export {
        name: Option<String>,
        #[arg(long)]
        all: bool,
        dir: Option<PathBuf>,
    },
    /// Compare every record with its original on disk
    Verify,
}

fn run(command: LibCmd) -> Result<bool, String> {
    if std::env::var_os("H1_UNIT").is_some() {
        return Err("the skill library is not for units".into());
    }
    let lib = Library::at(h1::scope::home());
    let home = library::user_home();
    let mut ok = true;
    let lines = match command {
        LibCmd::Import { paths, dry_run } => lib.import(&home, &paths, dry_run)?,
        LibCmd::Ls { kind, agent } => lib.ls(kind.as_deref(), agent.as_deref())?,
        LibCmd::Show { name } => lib.show(&name)?,
        LibCmd::Log { name } => lib.log(&name)?,
        LibCmd::Export { name, all, dir } => {
            let (name, dir) = match (all, name, dir) {
                (true, Some(dir), None) => (None, PathBuf::from(dir)),
                (true, None, Some(dir)) => (None, dir),
                (false, Some(name), Some(dir)) => (Some(name), dir),
                _ => return Err("use: h1-lib export NAME DIR, or h1-lib export --all DIR".into()),
            };
            lib.export(name.as_deref(), all, &dir)?
        }
        LibCmd::Verify => {
            let (lines, good) = lib.verify(&home)?;
            ok = good;
            lines
        }
    };
    for line in lines {
        println!("{line}");
    }
    Ok(ok)
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("h1-lib: {e}");
            ExitCode::FAILURE
        }
    }
}
