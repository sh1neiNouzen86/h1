//! Units run in the bunker by default where H1 knows what their program
//! needs. This decides whether a house's units do, and which folders one gets.

use crate::bunker::{self, Policy};
use crate::env::Vars;
use crate::plan::House;
use crate::signin::Kind;
use std::path::{Path, PathBuf};

/// Toolchain folders under HOME that build tools read. Not `~/.cargo` as a
/// whole: it holds the registry token.
const TOOLCHAINS: [&str; 8] = [
    ".cargo/bin",
    ".cargo/registry",
    ".cargo/git",
    ".cargo/config.toml",
    ".rustup",
    ".config/mise",
    ".local/share/mise",
    ".local/state/mise",
];

/// Whether a house's units are sandboxed, or why not. From the plan and the
/// sign-in alone: the kernel is asked when a unit starts.
pub fn wanted(house: &House, signin: &Kind) -> Result<(), String> {
    if !house.acp.is_empty() {
        return Err("an acp house is one shared process".into());
    }
    match (house.bunker, signin) {
        (Some(false), _) => Err("bunker = false".into()),
        (Some(true), _) => Ok(()),
        (None, Kind::Own(reason)) => Err((*reason).into()),
        (None, Kind::Private) if loads_extension(&house.run) => {
            Err("it loads its own extension, whose files H1 cannot know; \
             add bunker = true and read = [...]"
                .into())
        }
        (None, Kind::Private) => Ok(()),
    }
}

fn extension_flag(arg: &str) -> bool {
    arg == "-e" || arg == "--extension"
}

fn loads_extension(run: &[String]) -> bool {
    run.windows(2)
        .any(|w| extension_flag(&w[0]) && !w[1].starts_with("builtin:"))
}

/// What one unit's folders are made from.
pub struct Needs<'a> {
    pub scope: &'a Path,
    pub cwd: &'a Path,
    /// The program and its arguments, without the brief.
    pub argv: &'a [String],
    pub env: &'a Vars,
    /// What H1 made for this unit alone to write. Never a folder H1 writes
    /// into from outside: a planted link there would lead it anywhere.
    pub own: &'a [PathBuf],
    /// What H1 itself hands the program to read.
    pub handed: &'a [PathBuf],
    pub read: &'a [String],
    pub write: &'a [String],
}

struct Home(Option<PathBuf>);

impl Home {
    /// Too much to hand out: the home folder, one above it, or a folder the
    /// bunker replaces.
    fn wide(&self, at: &Path) -> bool {
        self.0.as_deref().is_some_and(|h| h.starts_with(at))
            || bunker::HIDDEN.iter().any(|h| Path::new(h).starts_with(at))
    }
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// The repository behind a git worktree: its shared folder and this
/// worktree's own. Only when the repository points back here, since a unit
/// that rewrote the link must not be handed another repository next time.
fn git_data(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let common = bunker::worktree_repository(dir)?;
    let link = std::fs::read_to_string(dir.join(".git")).ok()?;
    let own = std::fs::canonicalize(dir.join(link.strip_prefix("gitdir:")?.trim())).ok()?;
    let back = std::fs::read_to_string(own.join("gitdir")).ok()?;
    let back = std::fs::canonicalize(own.join(back.trim())).ok()?;
    (back == std::fs::canonicalize(dir.join(".git")).ok()?).then_some((common, own))
}

/// The program's own files, when they are not in a system folder.
fn program(argv: &[String], env: &Vars, home: &Home) -> Option<PathBuf> {
    let name = argv.first()?;
    let found = if name.contains('/') {
        PathBuf::from(name)
    } else {
        std::env::split_paths(env.get("PATH")?)
            .map(|dir| dir.join(name))
            .find(|at| at.is_file())?
    };
    let found = std::fs::canonicalize(found).ok()?;
    // A package needs its neighbours.
    let parts: Vec<_> = found.components().collect();
    if let Some(at) = parts.iter().position(|p| p.as_os_str() == "node_modules") {
        return Some(parts[..=at].iter().collect());
    }
    match found.parent() {
        Some(dir) if !home.wide(dir) => Some(dir.to_owned()),
        _ => Some(found),
    }
}

/// The folders a unit may use.
pub fn policy(n: &Needs) -> Result<Policy, String> {
    let home = Home(
        n.env
            .get("HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .map(|h| real(&h)),
    );
    let named = |text: &str| real(&n.scope.join(text));
    // Refuses a working folder or scope too wide to hand out.
    let mut policy = Policy::for_workdir(n.cwd)?;
    let scope = Policy::for_workdir(n.scope)?.write.remove(0);
    for folder in [&scope].into_iter().chain(n.own) {
        if home.wide(folder) {
            return Err(format!("bunker: {} is too wide", folder.display()));
        }
        policy.write.push(real(folder));
    }
    for name in ["CARGO_TARGET_DIR", "TMPDIR"] {
        if let Some(dir) = n.env.get(name).map(|d| named(d))
            && dir.is_dir()
            && !home.wide(&dir)
        {
            policy.write.push(dir);
        }
    }
    for text in n.write {
        let dir = named(text);
        if home.wide(&dir) {
            return Err(format!("bunker: write = {text} is too wide"));
        }
        policy.write.push(dir);
    }
    // Commits from a worktree write to the repository it came from, never to
    // its hooks or settings.
    for folder in [n.cwd, n.scope] {
        let Some((common, own)) = git_data(folder) else {
            continue;
        };
        let hooks = common.join("hooks");
        std::fs::create_dir_all(&hooks).map_err(|e| format!("{}: {e}", hooks.display()))?;
        policy.pins.push(hooks);
        policy.pins.push(common.join("config"));
        policy.pins.push(own.join("config.worktree"));
        policy.write.push(common);
    }
    let path = n.env.get("PATH").map(String::as_str).unwrap_or_default();
    policy.read.extend(
        std::env::split_paths(path)
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .filter(|p| !home.wide(p)),
    );
    if let Some(at) = &home.0 {
        policy.read.extend(TOOLCHAINS.iter().map(|t| at.join(t)));
    }
    for name in ["CARGO_HOME", "RUSTUP_HOME"] {
        if let Some(dir) = n.env.get(name) {
            let dir = named(dir);
            if name == "RUSTUP_HOME" {
                policy.read.push(dir);
            } else {
                policy
                    .read
                    .extend(["bin", "registry", "git", "config.toml"].map(|f| dir.join(f)));
            }
        }
    }
    policy.read.extend(program(n.argv, n.env, &home));
    // Files the command names. An extension imports its neighbours.
    let mut before = "";
    for arg in n.argv.iter().skip(1) {
        let at = Path::new(arg);
        if before == "--session-dir" {
            let dir = named(arg);
            if !home.wide(&dir) && !n.own.iter().any(|own| dir.starts_with(real(own))) {
                std::fs::create_dir_all(&dir).map_err(|e| format!("{arg}: {e}"))?;
                policy.write.push(dir);
            }
        } else if at.is_absolute() && at.exists() {
            let at = real(at);
            match at.parent() {
                Some(dir) if extension_flag(before) && !home.wide(dir) => {
                    policy.read.push(dir.to_owned());
                }
                _ if !home.wide(&at) => policy.read.push(at),
                _ => {}
            }
        }
        before = arg;
    }
    policy.read.extend(n.handed.iter().cloned());
    policy.read.extend(n.read.iter().map(|text| named(text)));
    Ok(policy)
}

/// Whether this kernel lets a command start inside `policy`.
pub fn usable(policy: &Policy, dir: &Path) -> Result<(), String> {
    let ran = std::process::Command::new(under(policy)?.remove(0))
        .args(&under(policy)?[1..])
        .arg("true")
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("bunker: {e}"))?;
    if ran.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&ran.stderr);
    Err(said
        .lines()
        .next()
        .unwrap_or("bunker: it will not start")
        .to_owned())
}

/// The words that go in front of a command to run it inside `policy`.
///
/// The launcher is this very program, even after an upgrade has replaced the
/// file it was started from: a path to that file would stop working, and the
/// unit would run outside.
pub fn under(policy: &Policy) -> Result<Vec<String>, String> {
    Ok(vec![
        "/proc/self/exe".into(),
        "__bunker".into(),
        serde_json::to_string(policy).map_err(|e| format!("bunker: {e}"))?,
        "--".into(),
    ])
}
