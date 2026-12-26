//! `h1 tally`: one quick count of what H1 is using now.
//!
//! Jobs and daemons come from H1's own daemon records under its home:
//! each recorded daemon is pinged and asked for its state, dead records
//! are skipped and no daemon is started by looking. Memory and CPU come
//! from `ps`, summed over each live daemon and everything under it.
//! Disk is the size of H1's home, the shared build folder when
//! `CARGO_TARGET_DIR` names one, and the free space on that filesystem.

use crate::client::{Client, Info, info_file};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// How long one tally waits for the daemons to answer.
const ANSWER_BY: Duration = Duration::from_secs(2);

/// One process as `ps` reports it: resident memory in KiB, CPU as a
/// percentage of one core over the process's life.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub rss_kb: u64,
    pub cpu: f64,
}

/// Parse `ps -eo pid=,ppid=,rss=,pcpu=` output, skipping anything odd.
pub fn parse_ps(text: &str) -> Vec<Proc> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some(Proc {
                pid: fields.next()?.parse().ok()?,
                ppid: fields.next()?.parse().ok()?,
                rss_kb: fields.next()?.parse().ok()?,
                cpu: fields.next()?.parse().ok()?,
            })
        })
        .collect()
}

/// Daemons present, and memory (MiB) and CPU summed over the roots and
/// every process under them.
pub fn tree_totals(procs: &[Proc], roots: &[u32]) -> (usize, f64, f64) {
    let mut ours: HashSet<u32> = roots
        .iter()
        .copied()
        .filter(|pid| procs.iter().any(|p| p.pid == *pid))
        .collect();
    let daemons = ours.len();
    loop {
        let more: Vec<u32> = procs
            .iter()
            .filter(|p| ours.contains(&p.ppid) && !ours.contains(&p.pid))
            .map(|p| p.pid)
            .collect();
        if more.is_empty() {
            break;
        }
        ours.extend(more);
    }
    let mem = procs
        .iter()
        .filter(|p| ours.contains(&p.pid))
        .map(|p| p.rss_kb)
        .sum::<u64>() as f64
        / 1024.0;
    let cpu = procs
        .iter()
        .filter(|p| ours.contains(&p.pid))
        .map(|p| p.cpu)
        .sum();
    (daemons, mem, cpu)
}

/// Unit states counted by name.
pub fn count_states<'a>(states: impl IntoIterator<Item = &'a str>) -> BTreeMap<String, u64> {
    let mut count = BTreeMap::new();
    for state in states {
        *count.entry(state.to_owned()).or_insert(0) += 1;
    }
    count
}

/// Apparent size of a file or folder tree. Links are counted, not followed.
pub fn dir_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| dir_bytes(&entry.path()))
                .sum()
        })
        .unwrap_or(0)
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// The four lines `h1 tally` prints.
pub fn render(
    jobs: &BTreeMap<String, u64>,
    mem_mb: f64,
    cpu: f64,
    daemons: usize,
    state_bytes: u64,
    build_bytes: Option<u64>,
    free_bytes: Option<u64>,
) -> String {
    let jobs = if jobs.is_empty() {
        "none".to_owned()
    } else {
        jobs.iter()
            .map(|(state, n)| format!("{n} {state}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mem_mb = if mem_mb == 0.0 { 0.0 } else { mem_mb };
    let cpu = if cpu == 0.0 { 0.0 } else { cpu };
    let mut disk = vec![format!("H1 state {:.1} GB", gb(state_bytes))];
    if let Some(build) = build_bytes {
        disk.push(format!("shared build folder {:.1} GB", gb(build)));
    }
    if let Some(free) = free_bytes {
        disk.push(format!("free {:.1} GB", gb(free)));
    }
    format!(
        "H1 count\njobs: {jobs}\nH1 and its agents: {mem_mb:.0} MB memory, {cpu:.0}% of one core, {daemons} daemons\ndisk: {}\n",
        disk.join(", ")
    )
}

/// Live daemon pids and their unit states, from the records under `home`.
fn live(home: &Path) -> (Vec<u32>, Vec<String>) {
    let mut infos = Vec::new();
    if let Ok(entries) = std::fs::read_dir(home.join("scopes")) {
        for entry in entries.flatten() {
            if let Ok(text) = std::fs::read_to_string(info_file(&entry.path()))
                && let Ok(info) = serde_json::from_str::<Info>(&text)
            {
                infos.push(info);
            }
        }
    }
    // Ask in parallel, like the hub: a daemon that has not answered by
    // the deadline is left out this time.
    let (tx, rx) = std::sync::mpsc::channel();
    for info in infos {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let client = Client::from_info(info.clone());
            let Ok(ping) = client.call("ping", json!({})) else {
                return;
            };
            if ping["stopping"] == true {
                return;
            }
            let states = client
                .call("state", json!({ "screens": false }))
                .map(|state| {
                    state["run"]["units"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|unit| unit["state"].as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let _ = tx.send((info.pid, states));
        });
    }
    drop(tx);
    let end = Instant::now() + ANSWER_BY;
    let (mut pids, mut states) = (Vec::new(), Vec::new());
    while let Ok((pid, mut found)) = rx.recv_timeout(end.saturating_duration_since(Instant::now()))
    {
        if !pids.contains(&pid) {
            pids.push(pid);
            states.append(&mut found);
        }
    }
    (pids, states)
}

fn ps() -> Vec<Proc> {
    Command::new("ps")
        .args(["-eo", "pid=,ppid=,rss=,pcpu="])
        .output()
        .map(|out| parse_ps(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default()
}

/// Bytes free for an unprivileged writer on `path`'s filesystem,
/// looking at the nearest ancestor that exists.
#[cfg(unix)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    for at in path.ancestors() {
        let Ok(c) = std::ffi::CString::new(at.as_os_str().as_bytes()) else {
            continue;
        };
        // SAFETY: statvfs fills the zeroed struct.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0 {
            return Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64));
        }
    }
    None
}

#[cfg(not(unix))]
fn free_bytes(_path: &Path) -> Option<u64> {
    None
}

/// The tally for the H1 home at `home`.
pub fn report(home: &Path) -> String {
    let (pids, states) = live(home);
    let procs = ps();
    let (daemons, mem, cpu) = tree_totals(&procs, &pids);
    // With no `ps` to ask, the live records still say how many daemons.
    let daemons = if procs.is_empty() {
        pids.len()
    } else {
        daemons
    };
    let build = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .map(|path| dir_bytes(&path));
    render(
        &count_states(states.iter().map(String::as_str)),
        mem,
        cpu,
        daemons,
        dir_bytes(home),
        build,
        free_bytes(home),
    )
}
