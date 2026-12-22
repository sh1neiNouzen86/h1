//! `h1 doctor`: rename/migration diagnostics. Prints names and paths only, never values
//! from any registry file. Semantics: attention (exit 1) = an old registry (the temp-dir
//! one the pre-rename tool actually used, or the home-dir one) still holds sessions, the
//! old binary is still on PATH, `h1` is missing from PATH, a skill link is broken, a
//! link left by the retired lab-commander skill is still installed, an old-binary
//! process is still running.
//! Informational only (never attention): the current registry dir not being
//! created yet, an old registry existing with no sessions, a `labctl` on PATH
//! (it only execs `h1`), and absent skill links.
//! With `--fix-hints` it also prints, after the findings, the exact shell command
//! for each fixable finding (kill a stale process, re-link a broken h1-orchestrator
//! skill link, remove a retired link or the stale binary); hints are printed only, never executed,
//! and findings with no safe one-line fix (either old registry) get no hint.
//! It also prints the two system-one lines from `battleplan::pick::doctor_report`
//! (where system-one was found, or that it was not found, plus a sample pick);
//! those lines are informational only, never attention. With
//! `--set-system-one <dir>` it first validates and stores that system-one
//! package directory via `battleplan::pick::store_system_one_dir`, then diagnoses.
//! The re-link source is copied verbatim from an h1-orchestrator skill link that
//! already resolves (never derived from the cwd, the executable, or a checkout);
//! when no such link resolves, a fallback line replaces the re-link hint. The
//! stale-binary `rm` hint is preceded by a warning line, because scripts that call
//! the old binary stop working until their checkout is updated.

use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;

/// Directory name of the pre-rename registry under the home dir (functional literal:
/// doctor exists to detect the old location, so it must name it).
const OLD_REGISTRY_DIR_NAME: &str = ".agent-cli-lab";
/// File name of the pre-rename binary (functional literal, same reason).
const OLD_BINARY_NAME: &str = "agent-cli-lab";
/// Directory name of the pre-rename registry inside the temp dir: the old tool
/// resolved its registry the same way h1 does, so its real registry is
/// `<temp dir>/agent-cli-lab`, not the home-dir location (functional literal).
const OLD_TEMP_REGISTRY_DIR_NAME: &str = "agent-cli-lab";
/// Warning printed as a hint immediately above the stale-binary `rm` hint (verbatim).
const RM_OLD_BINARY_WARNING: &str = "only after your agent-toolkit checkout contains the h1 rename (git pull); scripts that still call the old binary stop working until then";
/// The orchestration skill whose links doctor checks.
const SKILL_NAME: &str = "h1-orchestrator";
/// Printed as a hint instead of any `ln -sfn` line when no h1-orchestrator skill
/// link resolves to copy the target from (verbatim).
const NO_WORKING_SKILL_LINK_HINT: &str =
    "no working skill link to copy: run skills/h1-orchestrator/install.sh from your checkout";
/// The skill that h1-orchestrator replaced, and the tools it linked into ~/.local/bin.
const RETIRED_SKILL_NAME: &str = "lab-commander";
const RETIRED_TOOLS: [&str; 5] = ["labctl", "lab-gui", "lab-clean", "lab-team", "lab-watch"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LinkState {
    Ok,
    Broken,
    Absent,
}

struct Inputs {
    registry_dir: PathBuf,
    registry_exists: bool,
    dead_sessions: Vec<String>,
    old_registry_dir: PathBuf,
    old_registry_exists: bool,
    old_sessions: usize,
    h1_on_path: Option<PathBuf>,
    old_binary_on_path: Option<PathBuf>,
    labctl_on_path: Option<PathBuf>,
    skill_links: Vec<(PathBuf, LinkState)>,
    retired_links: Vec<PathBuf>,

    old_temp_registry_dir: PathBuf,
    old_temp_registry_exists: bool,
    old_temp_sessions: usize,
    processes: Vec<String>,
    fix_hints: bool,
    skill_source: Option<PathBuf>,
    system_one_lines: Vec<String>,
    leaked_line: Option<String>,
}

pub struct Report {
    pub lines: Vec<String>,
    pub attention: bool,
}

/// Pure assessment: turn the gathered facts into printable lines and the verdict.
fn assess(inputs: &Inputs) -> Report {
    let mut lines = Vec::new();
    let mut attention = false;
    let mut hints: Vec<String> = Vec::new();
    lines.push(format!(
        "registry dir: {} ({})",
        inputs.registry_dir.display(),
        if inputs.registry_exists {
            "exists"
        } else {
            "not created yet"
        }
    ));
    for name in &inputs.dead_sessions {
        lines.push(format!(
            "session {name} has a record but no host: h1 recover -n {name} would fix it"
        ));
    }
    if inputs.old_temp_sessions > 0 {
        attention = true;
        lines.push(format!(
            "old registry {} still holds {} sessions: those labs do not show in h1 list",
            inputs.old_temp_registry_dir.display(),
            inputs.old_temp_sessions
        ));
    } else {
        lines.push(format!(
            "old registry dir: {} ({})",
            inputs.old_temp_registry_dir.display(),
            if inputs.old_temp_registry_exists {
                "present, 0 sessions"
            } else {
                "not present"
            }
        ));
    }
    if inputs.old_sessions > 0 {
        attention = true;
        lines.push(format!(
            "warning: old registry {} still holds {} session(s) while {} is in use - old labs will not show in h1 list",
            inputs.old_registry_dir.display(),
            inputs.old_sessions,
            inputs.registry_dir.display()
        ));
    } else {
        lines.push(format!(
            "old registry dir: {} ({})",
            inputs.old_registry_dir.display(),
            if inputs.old_registry_exists {
                "exists, no sessions"
            } else {
                "not present"
            }
        ));
    }
    match &inputs.h1_on_path {
        Some(path) => lines.push(format!("h1 on PATH: {}", path.display())),
        None => {
            attention = true;
            lines.push("h1 on PATH: not found".to_string());
        }
    }
    match &inputs.old_binary_on_path {
        Some(path) => {
            attention = true;
            lines.push(format!(
                "old binary {OLD_BINARY_NAME} on PATH: {} (stale, pre-rename)",
                path.display()
            ));
            hints.push(RM_OLD_BINARY_WARNING.to_string());
            hints.push(format!("rm {}", path.display()));
        }
        None => lines.push(format!("old binary {OLD_BINARY_NAME} on PATH: not found")),
    }
    match &inputs.labctl_on_path {
        Some(path) => lines.push(format!(
            "labctl shim on PATH: {} (retired, execs h1: call h1 directly)",
            path.display()
        )),
        None => lines.push("labctl shim on PATH: not found".to_string()),
    }
    for (link, state) in &inputs.skill_links {
        match state {
            LinkState::Ok => lines.push(format!("skill link {}: ok", link.display())),
            LinkState::Broken => {
                attention = true;
                lines.push(format!("skill link {}: broken", link.display()));
                if link.file_name().is_some_and(|name| name == SKILL_NAME) {
                    if let Some(source) = &inputs.skill_source {
                        hints.push(format!("ln -sfn {} {}", source.display(), link.display()));
                    } else if !hints.iter().any(|hint| hint == NO_WORKING_SKILL_LINK_HINT) {
                        hints.push(NO_WORKING_SKILL_LINK_HINT.to_string());
                    }
                }
            }
            LinkState::Absent => {
                lines.push(format!("skill link {}: not installed", link.display()))
            }
        }
    }
    for link in &inputs.retired_links {
        attention = true;
        lines.push(format!(
            "retired link {}: still installed (lab-commander was replaced by h1-orchestrator)",
            link.display()
        ));
        hints.push(format!("rm {}", link.display()));
    }
    for line in &inputs.system_one_lines {
        lines.push(line.clone());
    }
    for finding in process_findings(&inputs.processes) {
        attention |= finding.attention;
        lines.push(finding.line);
        if let Some(hint) = finding.hint {
            hints.push(hint);
        }
    }
    if let Some(line) = &inputs.leaked_line {
        attention = true;
        lines.push(line.clone());
    }
    if inputs.fix_hints && !hints.is_empty() {
        lines.push("fix hints (print only, not executed):".to_string());
        for hint in &hints {
            lines.push(format!("  {hint}"));
        }
    }
    lines.push(
        if attention {
            "doctor: attention needed"
        } else {
            "doctor: ok"
        }
        .to_string(),
    );
    Report { lines, attention }
}

fn find_on_path(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn link_state(path: &Path) -> LinkState {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        // A symlink whose target metadata resolves is ok; dangling is broken.
        if fs::metadata(path).is_ok() {
            LinkState::Ok
        } else {
            LinkState::Broken
        }
    } else if path.exists() {
        LinkState::Ok
    } else {
        LinkState::Absent
    }
}

/// Names of sessions with a registry record in `dir` whose host does not answer on its
/// socket: `h1 recover` would fix them. Names only, never values from the record.
fn dead_session_names(dir: &Path) -> Vec<String> {
    crate::session::entries_in(dir)
        .into_iter()
        .filter(|entry| {
            crate::commands::request_with_timeout(
                Path::new(&entry.socket),
                serde_json::json!({ "op": "screen" }),
                Duration::from_millis(300),
            )
            .is_err()
        })
        .map(|entry| entry.name)
        .collect()
}

fn count_registry_sessions(dir: &Path) -> usize {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|item| {
            item.path()
                .extension()
                .is_some_and(|extension| extension == "json")
        })
        .count()
}

struct ProcessFinding {
    line: String,
    attention: bool,
    hint: Option<String>,
}

/// Lexically resolve `.`/`..` components (no filesystem access), so a path
/// spelled with `../..` compares by its resolved form.
fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Scan injected `ps`-style lines (`pid command...`) for pre-rename processes.
/// A process is the old binary only when the basename of its first token (after
/// stripping a login-shell leading `-`) is the old binary name, so `login`
/// wrappers, terminal processes and `h1` hosts whose arguments merely mention
/// the old name never match.
fn process_findings(processes: &[String]) -> Vec<ProcessFinding> {
    let mut findings = Vec::new();
    for raw in processes {
        let Some((pid, command)) = raw.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        let tokens: Vec<&str> = command.split_whitespace().collect();
        let Some(first) = tokens.first() else {
            continue;
        };
        let program = first.trim_start_matches('-');
        let base = Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if base == OLD_BINARY_NAME {
            let subcommand = tokens.get(1).copied().unwrap_or("");
            let line = if subcommand == "console" {
                format!("old console pid {pid} cannot see h1 labs: close it and use h1 list")
            } else {
                format!(
                    "old process pid {pid} ({subcommand}) runs the pre-rename binary: restart it as h1"
                )
            };
            findings.push(ProcessFinding {
                line,
                attention: true,
                hint: Some(format!("kill {pid}")),
            });
            continue;
        }
    }
    findings
}

/// The machine's process list, one `pid command` line per process (empty when
/// `ps` is unavailable, e.g. on Windows: no process findings then).
fn process_list() -> Vec<String> {
    std::process::Command::new("ps")
        .args(["-axo", "pid,command"])
        .output()
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Gather the facts from a concrete environment and assess them. `home`,
/// `temp_dir` and `path_dirs` are parameters (not read from the process env
/// here) so tests can run the whole diagnosis against temp dirs.
#[allow(clippy::too_many_arguments)] // every input is injected so tests can fake the whole environment
/// Line flagging resources whose owning run has no session entry left in
/// `registry_dir`, or `None` when nothing leaked. Live runs are the stems of
/// the `.json` session entries in the dir (every `.json` file except the
/// `resources.json` store itself); an unreadable dir means no live runs.
fn leaked_line(registry_dir: &Path, graphs_dir: &Path) -> Option<String> {
    let items = match crate::resources::load(registry_dir) {
        Ok(items) => items,
        Err(e) => return Some(format!("resources: registry unreadable: {e}")),
    };
    if items.is_empty() {
        return None;
    }
    // A run is live while it has a session entry, or (for a battleplan run, which claims under its
    // run id) while its manifest is in `graphs/`.
    let live: std::collections::HashSet<String> = fs::read_dir(registry_dir)
        .into_iter()
        .chain(fs::read_dir(graphs_dir))
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .filter(|stem| *stem != "resources")
                    .map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    let leaks = crate::resources::leaked(&items, &live);
    if leaks.is_empty() {
        return None;
    }
    let mut runs: Vec<&str> = leaks.iter().map(|record| record.run.as_str()).collect();
    runs.sort_unstable();
    runs.dedup();
    Some(format!(
        "resources: {} leaked from dead runs: {}",
        leaks.len(),
        runs.join(", ")
    ))
}

/// What `diagnose_inner` looks at: the machine as the caller found it, before anything is judged.
struct Sources<'a> {
    registry_dir: &'a Path,
    graphs_dir: &'a Path,
    home: &'a Path,
    temp_dir: &'a Path,
    path_dirs: &'a [PathBuf],
    processes: &'a [String],
    fix_hints: bool,
    system_one_lines: &'a [String],
}

fn diagnose_inner(sources: Sources<'_>) -> Report {
    let Sources {
        registry_dir,
        graphs_dir,
        home,
        temp_dir,
        path_dirs,
        processes,
        fix_hints,
        system_one_lines,
    } = sources;
    let old_registry_dir = home.join(OLD_REGISTRY_DIR_NAME);
    let old_temp_registry_dir = temp_dir.join(OLD_TEMP_REGISTRY_DIR_NAME);
    let skill_dirs = [
        home.join(".claude").join("skills"),
        home.join(".codex").join("skills"),
        home.join(".pi").join("agent").join("skills"),
    ];
    let skill_link_candidates: Vec<PathBuf> =
        skill_dirs.iter().map(|dir| dir.join(SKILL_NAME)).collect();
    // Anything still at a path the retired skill used to occupy, link or not.
    let retired_links: Vec<PathBuf> = skill_dirs
        .iter()
        .map(|dir| dir.join(RETIRED_SKILL_NAME))
        .chain(
            RETIRED_TOOLS
                .iter()
                .map(|tool| home.join(".local").join("bin").join(tool)),
        )
        .filter(|path| fs::symlink_metadata(path).is_ok())
        .collect();
    let skill_links: Vec<(PathBuf, LinkState)> = skill_link_candidates
        .iter()
        .map(|link| (link.clone(), link_state(link)))
        .collect();
    // The ONLY re-link source: the verbatim target of an h1-orchestrator skill
    // link that already resolves. Never derived from cwd/current_exe/roots.
    let skill_source = skill_links
        .iter()
        .filter(|(link, state)| {
            *state == LinkState::Ok && link.file_name().is_some_and(|name| name == SKILL_NAME)
        })
        .find_map(|(link, _)| resolved_link_target(link));
    let inputs = Inputs {
        registry_dir: registry_dir.to_path_buf(),
        registry_exists: registry_dir.is_dir(),
        dead_sessions: dead_session_names(registry_dir),
        old_registry_exists: old_registry_dir.is_dir(),
        old_sessions: count_registry_sessions(&old_registry_dir),
        old_registry_dir,
        old_temp_registry_exists: old_temp_registry_dir.is_dir(),
        old_temp_sessions: count_registry_sessions(&old_temp_registry_dir),
        old_temp_registry_dir,
        processes: processes.to_vec(),
        fix_hints,
        skill_source,
        system_one_lines: system_one_lines.to_vec(),
        h1_on_path: find_on_path(path_dirs, "h1"),
        old_binary_on_path: find_on_path(path_dirs, OLD_BINARY_NAME),
        labctl_on_path: find_on_path(path_dirs, "labctl"),
        skill_links,
        retired_links,

        leaked_line: leaked_line(registry_dir, graphs_dir),
    };
    assess(&inputs)
}

/// Plain diagnosis (no fix hints), as used by the existing tests.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn diagnose(
    registry_dir: &Path,
    home: &Path,
    temp_dir: &Path,
    path_dirs: &[PathBuf],
    processes: &[String],
) -> Report {
    // Manifests live at base/graphs, beside the scoped registry dir, not inside it.
    let graphs_dir = registry_dir
        .parent()
        .map(|parent| parent.join("graphs"))
        .unwrap_or_else(|| registry_dir.join("graphs"));
    diagnose_inner(Sources {
        registry_dir,
        graphs_dir: &graphs_dir,
        home,
        temp_dir,
        path_dirs,
        processes,
        fix_hints: false,
        system_one_lines: &[],
    })
}

#[test]
fn leaked_resources_and_retired_lab_commander_links_need_attention() {
    // from leaked_resources_need_attention:
    let base = std::env::temp_dir().join(format!("h1-doctor-leak-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let registry = base.join("registry");
    let home = base.join("home");
    let temp = base.join("temp");
    fs::create_dir_all(&registry).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&temp).unwrap();
    crate::resources::alloc(
        &registry,
        crate::resources::Kind::Tmp,
        "/tmp/leaked-thing",
        "dead-run",
    )
    .unwrap();
    let report = diagnose(&registry, &home, &temp, &[], &[]);
    assert!(report.attention, "lines: {:?}", report.lines);
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.contains("leaked") && line.contains("dead-run")),
        "lines: {:?}",
        report.lines
    );
    // A manifest inside the scoped registry does not count.
    fs::create_dir_all(registry.join("graphs")).unwrap();
    fs::write(registry.join("graphs").join("dead-run.json"), "{}").unwrap();
    let report = diagnose(&registry, &home, &temp, &[], &[]);
    assert!(
        report.lines.iter().any(|line| line.contains("leaked")),
        "scoped graphs/ is not the manifest dir: {:?}",
        report.lines
    );
    // A battleplan run claims under its run id; its manifest in base/graphs makes it live.
    fs::create_dir_all(base.join("graphs")).unwrap();
    fs::write(base.join("graphs").join("dead-run.json"), "{}").unwrap();
    let report = diagnose(&registry, &home, &temp, &[], &[]);
    assert!(
        !report.lines.iter().any(|line| line.contains("leaked")),
        "a run with a manifest is live: {:?}",
        report.lines
    );
    let _ = fs::remove_dir_all(&base);
    // from retired_lab_commander_links_need_attention_and_get_rm_hints:
    let base = std::env::temp_dir().join(format!("h1-doctor-retired-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let registry = base.join("registry");
    let home = base.join("home");
    let temp = base.join("temp");
    for dir in [&registry, &temp] {
        fs::create_dir_all(dir).unwrap();
    }
    let skill = home
        .join(".pi")
        .join("agent")
        .join("skills")
        .join("lab-commander");
    let tool = home.join(".local").join("bin").join("lab-watch");
    for path in [&skill, &tool] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "old").unwrap();
    }
    let quiet = diagnose(&registry, &home, &temp, &[], &[]);
    assert!(quiet.attention, "lines: {:?}", quiet.lines);
    for path in [&skill, &tool] {
        let line = format!(
            "retired link {}: still installed (lab-commander was replaced by h1-orchestrator)",
            path.display()
        );
        assert!(
            quiet.lines.contains(&line),
            "missing {line:?} in {:?}",
            quiet.lines
        );
    }
    let report = diagnose_inner(Sources {
        registry_dir: &registry,
        graphs_dir: &registry.parent().unwrap().join("graphs"),
        home: &home,
        temp_dir: &temp,
        path_dirs: &[],
        processes: &[],
        fix_hints: true,
        system_one_lines: &[],
    });
    for path in [&skill, &tool] {
        let hint = format!("  rm {}", path.display());
        assert!(
            report.lines.contains(&hint),
            "missing {hint:?} in {:?}",
            report.lines
        );
    }
    // The new skill's links are checked in every agent's skill dir, Pi's included.
    let pi_link = home
        .join(".pi")
        .join("agent")
        .join("skills")
        .join("h1-orchestrator");
    let line = format!("skill link {}: not installed", pi_link.display());
    assert!(
        quiet.lines.contains(&line),
        "missing {line:?} in {:?}",
        quiet.lines
    );
    let _ = fs::remove_dir_all(&base);
}

/// The verbatim target of a link that already resolves: its stored symlink
/// target (a relative target resolved against the link's directory), or the
/// canonical path itself when the path is a real directory/file. This is the
/// only source a re-link hint may copy; it is never derived from the cwd,
/// the current executable, or any checkout/worktree root.
fn resolved_link_target(link: &Path) -> Option<PathBuf> {
    if let Ok(target) = fs::read_link(link) {
        if target.is_absolute() {
            Some(target)
        } else {
            link.parent()
                .map(|parent| normalize_path(&parent.join(&target)))
        }
    } else if link.exists() {
        fs::canonicalize(link).ok()
    } else {
        None
    }
}

pub fn run(fix_hints: bool, set_system_one: Option<&Path>, check_nodes: bool) -> Result<i32> {
    if let Some(dir) = set_system_one {
        crate::battleplan::pick::store_system_one_dir(dir)?;
        println!("system-one: stored {}", dir.display());
    }
    // An `up` that was killed part-way is rolled back here as on the next up, down or reap, so
    // the leak report below sees what is left after recovery.
    if let Ok(bin) = env::current_exe() {
        let runner = crate::battleplan::cli::ProcessRunner { bin };
        for line in crate::battleplan::cli::heal_known_runs(&runner) {
            println!("{line}");
        }
    }
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let path_dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect())
        .unwrap_or_default();
    let system_one_lines = crate::battleplan::pick::doctor_report(None);
    let mut report = diagnose_inner(Sources {
        registry_dir: &crate::session::session_dir(),
        graphs_dir: &crate::battleplan::manifest::dir(),
        home: &home,
        temp_dir: &env::temp_dir(),
        path_dirs: &path_dirs,
        processes: &process_list(),
        fix_hints,
        system_one_lines: &system_one_lines,
    });

    // Daemon & socket permission health checks (0600 on Unix).
    let daemon_sock = crate::session::daemon_socket();
    let mut extra_lines = Vec::new();
    match crate::commands::request_with_timeout(
        &daemon_sock,
        serde_json::json!({ "op": "daemon_status" }),
        Duration::from_millis(400),
    ) {
        Ok(resp) => {
            let mode = resp
                .get("socket_mode")
                .and_then(|v| v.as_str())
                .unwrap_or("ok");
            extra_lines.push(format!(
                "h1 daemon: running (pid {}, sessions {}, socket {} mode {})",
                resp["pid"],
                resp["session_count"],
                daemon_sock.display(),
                mode
            ));
            #[cfg(unix)]
            if mode != "0600" && mode != "ok" {
                report.attention = true;
                extra_lines.push(format!(
                    "warning: daemon socket {} has mode {mode} (expected 0600)",
                    daemon_sock.display()
                ));
            }
        }
        Err(_) => {
            extra_lines.push(format!(
                "h1 daemon: not running (socket {}; optional: run `h1 daemon start`)",
                daemon_sock.display()
            ));
        }
    }
    if check_nodes {
        for (node, ok, detail) in crate::mesh::probe_remote_nodes() {
            extra_lines.push(format!("remote node {node}: {detail}"));
            if !ok {
                report.attention = true;
            }
        }
    }

    // Print base lines (insert extra diagnostics right before the final `doctor: ok|attention` verdict).
    let last_verdict = report.lines.pop();
    for line in &report.lines {
        println!("{line}");
    }
    for line in &extra_lines {
        println!("{line}");
    }
    let verdict = if report.attention {
        "doctor: attention needed"
    } else {
        last_verdict.as_deref().unwrap_or("doctor: ok")
    };
    println!("{verdict}");
    Ok(if report.attention { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = env::temp_dir().join(format!("h1-doctor-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");
        root
    }

    #[test]
    fn old_registries_clean_setup_and_system_one() {
        // from planted_old_registry_session_warns_on_one_line_and_needs_attention:
        let root = temp_root("oldreg");
        let registry = root.join("sessions");
        fs::create_dir_all(&registry).expect("registry");
        let home = root.join("home");
        let old_dir = home.join(OLD_REGISTRY_DIR_NAME);
        fs::create_dir_all(&old_dir).expect("old registry");
        fs::write(old_dir.join("oldlab.json"), "{}").expect("plant fake session");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        fs::write(bin.join("h1"), "fake").expect("fake h1");
        let report = diagnose(&registry, &home, &root.join("tmp"), &[bin], &[]);
        assert!(report.attention, "lines: {:?}", report.lines);
        let warnings: Vec<&String> = report
            .lines
            .iter()
            .filter(|line| line.contains("still holds"))
            .collect();
        assert_eq!(warnings.len(), 1, "lines: {:?}", report.lines);
        assert!(
            warnings[0].contains("will not show in h1 list"),
            "warning: {}",
            warnings[0]
        );
        let _ = fs::remove_dir_all(&root);
        // from temp_old_registry_with_sessions_needs_attention:
        let root = temp_root("tmpold");
        let registry = root.join("sessions");
        fs::create_dir_all(&registry).expect("registry");
        let home = root.join("home");
        fs::create_dir_all(&home).expect("home");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        fs::write(bin.join("h1"), "fake").expect("fake h1");
        let tmp = root.join("tmp");
        let old_temp = tmp.join(OLD_TEMP_REGISTRY_DIR_NAME);
        fs::create_dir_all(&old_temp).expect("old temp registry");
        fs::write(old_temp.join("a.json"), "{}").expect("session a");
        fs::write(old_temp.join("b.json"), "{}").expect("session b");
        fs::write(old_temp.join("notes.txt"), "x").expect("not a session");
        let report = diagnose(&registry, &home, &tmp, &[bin], &[]);
        assert!(report.attention, "lines: {:?}", report.lines);
        let expected = format!(
            "old registry {} still holds 2 sessions: those labs do not show in h1 list",
            old_temp.display()
        );
        assert!(
            report.lines.iter().any(|line| line == &expected),
            "lines: {:?}",
            report.lines
        );
        let _ = fs::remove_dir_all(&root);
        // from empty_temp_old_registry_is_informational:
        let root = temp_root("tmpempty");
        let tmp = root.join("tmp");
        let old_temp = tmp.join(OLD_TEMP_REGISTRY_DIR_NAME);
        fs::create_dir_all(&old_temp).expect("old temp registry");
        let report = report_in(&root, &[]);
        assert!(!report.attention, "lines: {:?}", report.lines);
        let expected = format!(
            "old registry dir: {} (present, 0 sessions)",
            old_temp.display()
        );
        assert!(
            report.lines.iter().any(|line| line == &expected),
            "lines: {:?}",
            report.lines
        );

        // from clean_temp_setup_needs_no_attention:
        let root = temp_root("clean");
        let registry = root.join("sessions");
        fs::create_dir_all(&registry).expect("registry");
        let home = root.join("home");
        fs::create_dir_all(&home).expect("home");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        fs::write(bin.join("h1"), "fake").expect("fake h1");
        let report = diagnose(&registry, &home, &root.join("tmp"), &[bin], &[]);
        assert!(!report.attention, "lines: {:?}", report.lines);
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.starts_with("registry dir:")),
            "lines: {:?}",
            report.lines
        );
        let _ = fs::remove_dir_all(&root);
        // from system_one_lines_are_informational_only:
        let root = temp_root("sysone");
        let registry = root.join("sessions");
        fs::create_dir_all(&registry).expect("registry");
        let home = root.join("home");
        fs::create_dir_all(&home).expect("home");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        fs::write(bin.join("h1"), "fake").expect("fake h1");
        let sys_lines = vec!["system-one: not found (looked: H1_SYSTEM_ONE_DIR (unset))".to_string(), "system-one sample pick: claude-sonnet-5-5 (via fallback: system-one unavailable: boom)".to_string()];
        let report = diagnose_inner(Sources {
            registry_dir: &registry,
            graphs_dir: &registry.parent().unwrap().join("graphs"),
            home: &home,
            temp_dir: &root.join("tmp"),
            path_dirs: &[bin],
            processes: &[],
            fix_hints: false,
            system_one_lines: &sys_lines,
        });
        assert!(!report.attention, "lines: {:?}", report.lines);
        assert!(
            report
                .lines
                .windows(2)
                .any(|w| w[0] == sys_lines[0] && w[1] == sys_lines[1]),
            "lines: {:?}",
            report.lines
        );
        assert_eq!(report.lines.last().map(String::as_str), Some("doctor: ok"));
        let _ = fs::remove_dir_all(&root);
        // from h1_hosts_and_login_wrappers_are_clean:
        let root = temp_root("cleanprocs");
        let processes: Vec<String> = vec![
            "35161 -/Users/x/.local/bin/h1 console --here --view labs".to_string(),
            "11396 /Users/x/.local/bin/h1 host --name fl --title agent-cli-lab -> h1 -- pi".to_string(),
            "81919 /usr/bin/login -flp x /bin/bash -c exec -l '/Users/x/.local/bin/agent-cli-lab' 'console'".to_string(),
        ];
        let report = report_in(&root, &processes);
        assert!(!report.attention, "lines: {:?}", report.lines);
        for forbidden in ["old console", "old process", "restart it"] {
            assert!(
                report.lines.iter().all(|line| !line.contains(forbidden)),
                "{forbidden:?} in {:?}",
                report.lines
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn fix_hints_resolved_link_old_processes_and_doctor_docs() {
        // from resolved_link_target_returns_the_stored_symlink_target:
        let root = temp_root("linksrc");
        let target = root.join("skill-target");
        fs::create_dir_all(&target).expect("target dir");
        let link = root.join("h1-orchestrator");
        std::os::unix::fs::symlink(&target, &link).expect("plant resolving link");
        assert_eq!(resolved_link_target(&link), Some(target));
        assert_eq!(resolved_link_target(&root.join("missing")), None);
        let _ = fs::remove_dir_all(&root);
        // from fix_hints_print_kill_ln_rm_and_skip_registries:
        let root = temp_root("hints");
        let registry = root.join("sessions");
        fs::create_dir_all(&registry).expect("registry");
        let home = root.join("home");
        let skill_source = root.join("skill-target");
        fs::create_dir_all(&skill_source).expect("skill target");
        let claude_dir = home.join(".claude").join("skills");
        fs::create_dir_all(&claude_dir).expect("claude link dir");
        std::os::unix::fs::symlink(&skill_source, claude_dir.join("h1-orchestrator"))
            .expect("plant resolving link");
        let decoy = root.join("repo").join("skills").join("h1-orchestrator");
        fs::create_dir_all(&decoy).expect("decoy checkout skill dir");
        let link_dir = home.join(".codex").join("skills");
        fs::create_dir_all(&link_dir).expect("link dir");
        let link = link_dir.join("h1-orchestrator");
        std::os::unix::fs::symlink(root.join("dead-target"), &link).expect("plant broken link");
        let tmp = root.join("tmp");
        let old_temp = tmp.join(OLD_TEMP_REGISTRY_DIR_NAME);
        fs::create_dir_all(&old_temp).expect("old temp registry");
        fs::write(old_temp.join("a.json"), "{}").expect("old session");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        fs::write(bin.join("h1"), "fake").expect("fake h1");
        fs::write(bin.join(OLD_BINARY_NAME), "fake").expect("stale binary");
        let processes: Vec<String> =
            vec!["81921 /Users/x/.local/bin/agent-cli-lab console".to_string()];
        let report = diagnose_inner(Sources {
            registry_dir: &registry,
            graphs_dir: &registry.parent().unwrap().join("graphs"),
            home: &home,
            temp_dir: &tmp,
            path_dirs: std::slice::from_ref(&bin),
            processes: &processes,
            fix_hints: true,
            system_one_lines: &[],
        });
        assert!(report.attention, "lines: {:?}", report.lines);
        for expected in [
            "fix hints (print only, not executed):".to_string(),
            "  kill 81921".to_string(),
            format!("  ln -sfn {} {}", skill_source.display(), link.display()),
            format!("  {RM_OLD_BINARY_WARNING}"),
            format!("  rm {}", bin.join(OLD_BINARY_NAME).display()),
        ] {
            assert!(
                report.lines.iter().any(|line| line == &expected),
                "missing {expected:?} in {:?}",
                report.lines
            );
        }
        let hint_lines: Vec<&String> = report
            .lines
            .iter()
            .filter(|line| line.starts_with("  "))
            .collect();
        assert_eq!(hint_lines.len(), 4, "hints: {hint_lines:?}");
        assert!(
            hint_lines
                .iter()
                .all(|line| !line.contains(&decoy.display().to_string())),
            "exe/cwd-style decoy path in {hint_lines:?}"
        );
        let rm_index = report
            .lines
            .iter()
            .position(|line| *line == format!("  rm {}", bin.join(OLD_BINARY_NAME).display()))
            .expect("rm hint");
        assert_eq!(
            report.lines[rm_index - 1],
            format!("  {RM_OLD_BINARY_WARNING}"),
            "warning must immediately precede rm: {:?}",
            report.lines
        );
        assert!(
            hint_lines
                .iter()
                .all(|line| !line.contains(&old_temp.display().to_string())),
            "registry hint in {hint_lines:?}"
        );
        let plain = diagnose(&registry, &home, &tmp, &[bin], &processes);
        assert_eq!(plain.attention, report.attention);
        assert!(
            plain
                .lines
                .iter()
                .all(|line| !line.contains("fix hints") && !line.starts_with("  kill")),
            "plain: {:?}",
            plain.lines
        );
        assert_eq!(report.lines.len(), plain.lines.len() + 5);
        let _ = fs::remove_dir_all(&root);
        // from fix_hints_without_a_resolving_skill_link_print_the_fallback:
        let root = temp_root("hintsnone");
        let registry = root.join("sessions");
        fs::create_dir_all(&registry).expect("registry");
        let home = root.join("home");
        for host in [".claude", ".codex"] {
            let dir = home.join(host).join("skills");
            fs::create_dir_all(&dir).expect("link dir");
            std::os::unix::fs::symlink(root.join("dead-target"), dir.join("h1-orchestrator"))
                .expect("plant broken link");
        }
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        fs::write(bin.join("h1"), "fake").expect("fake h1");
        let report = diagnose_inner(Sources {
            registry_dir: &registry,
            graphs_dir: &registry.parent().unwrap().join("graphs"),
            home: &home,
            temp_dir: &root.join("tmp"),
            path_dirs: &[bin],
            processes: &[],
            fix_hints: true,
            system_one_lines: &[],
        });
        assert!(report.attention, "lines: {:?}", report.lines);
        assert!(
            report
                .lines
                .iter()
                .any(|line| line == &format!("  {NO_WORKING_SKILL_LINK_HINT}")),
            "fallback missing in {:?}",
            report.lines
        );
        assert!(
            report.lines.iter().all(|line| !line.contains("ln -sfn")),
            "ln hint in {:?}",
            report.lines
        );
        assert_eq!(
            report
                .lines
                .iter()
                .filter(|line| line.contains(NO_WORKING_SKILL_LINK_HINT))
                .count(),
            1,
            "fallback exactly once in {:?}",
            report.lines
        );

        // from doctor_help_states_what_it_checks:
        use clap::CommandFactory;
        let command = crate::Cli::command();
        let doctor = command
            .find_subcommand("doctor")
            .expect("doctor subcommand is wired into the CLI");
        let help = doctor.clone().render_long_help().to_string();
        for needle in [
            "registry",
            "PATH",
            "skill links",
            "--fix-hints",
            "system-one",
            "--set-system-one",
        ] {
            assert!(help.contains(needle), "help missing {needle:?}: {help}");
        }
        // from every_doctor_line_kind_has_a_documented_sample_in_the_readme:
        // Every line kind `assess` / `process_findings` can emit (each status
        // variant, each process finding, the fix-hints header, each hint kind
        // incl. the rm warning and the no-resolving-link fallback, and both
        // verdicts) must have one verbatim sample in the README Doctor section.
        let readme = include_str!("../README.md");
        let samples = [
            "registry dir: /tmp/h1 (exists)",
            "registry dir: /tmp/h1 (not created yet)",
            "old registry /tmp/agent-cli-lab still holds 2 sessions: those labs do not show in h1 list",
            "old registry dir: /tmp/agent-cli-lab (present, 0 sessions)",
            "old registry dir: /tmp/agent-cli-lab (not present)",
            "warning: old registry /Users/x/.agent-cli-lab still holds 1 session(s) while /tmp/h1 is in use - old labs will not show in h1 list",
            "old registry dir: /Users/x/.agent-cli-lab (exists, no sessions)",
            "old registry dir: /Users/x/.agent-cli-lab (not present)",
            "h1 on PATH: /Users/x/.local/bin/h1",
            "h1 on PATH: not found",
            "old binary agent-cli-lab on PATH: /Users/x/.local/bin/agent-cli-lab (stale, pre-rename)",
            "old binary agent-cli-lab on PATH: not found",
            "labctl shim on PATH: /Users/x/.local/bin/labctl (retired, execs h1: call h1 directly)",
            "labctl shim on PATH: not found",
            "skill link /Users/x/.codex/skills/h1-orchestrator: ok",
            "skill link /Users/x/.codex/skills/h1-orchestrator: broken",
            "skill link /Users/x/.codex/skills/h1-orchestrator: not installed",
            "retired link /Users/x/.claude/skills/lab-commander: still installed (lab-commander was replaced by h1-orchestrator)",
            "system-one: found at /Users/x/system-one",
            "system-one: not found (looked: H1_SYSTEM_ONE_DIR (unset))",
            "system-one sample pick: claude-haiku-5-5 (via system-one: test-rule test reason)",
            "system-one sample pick: claude-sonnet-5-5 (via fallback: system-one chose unknown model claude-unknown-0)",
            "system-one sample pick: claude-sonnet-5-5 (via fallback: system-one unavailable: boom)",
            "old console pid 1234 cannot see h1 labs: close it and use h1 list",
            "old process pid 1235 (host) runs the pre-rename binary: restart it as h1",
            "doctor: ok",
            "doctor: attention needed",
            "fix hints (print only, not executed):",
            "  kill 1234",
            "  ln -sfn /Users/x/checkout/skills/h1-orchestrator /Users/x/.codex/skills/h1-orchestrator",
            "  no working skill link to copy: run skills/h1-orchestrator/install.sh from your checkout",
            "  only after your agent-toolkit checkout contains the h1 rename (git pull); scripts that still call the old binary stop working until then",
            "  rm /Users/x/.claude/skills/lab-commander",
            "  rm /Users/x/.local/bin/agent-cli-lab",
        ];
        for sample in samples {
            assert!(
                readme.contains(sample),
                "README Doctor section lacks a verbatim sample for line kind: {sample:?}"
            );
        }
        // from old_processes_need_attention:
        let root = temp_root("procs");
        let processes: Vec<String> = [
            "81921 -/Users/x/.local/bin/agent-cli-lab console --here --view labs",
            "4242 /Users/x/.local/bin/agent-cli-lab host --name ux",
        ]
        .iter()
        .map(|line| line.to_string())
        .collect();
        let report = report_in(&root, &processes);
        assert!(report.attention, "lines: {:?}", report.lines);
        for expected in [
            "old console pid 81921 cannot see h1 labs: close it and use h1 list",
            "old process pid 4242 (host) runs the pre-rename binary: restart it as h1",
        ] {
            assert!(
                report.lines.iter().any(|line| line == expected),
                "missing {expected:?} in {:?}",
                report.lines
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    fn report_in(root: &Path, processes: &[String]) -> Report {
        let registry = root.join("sessions");
        fs::create_dir_all(&registry).expect("registry");
        let home = root.join("home");
        fs::create_dir_all(&home).expect("home");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        fs::write(bin.join("h1"), "fake").expect("fake h1");
        diagnose(&registry, &home, &root.join("tmp"), &[bin], processes)
    }
}
