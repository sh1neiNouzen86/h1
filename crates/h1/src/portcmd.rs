//! `h1 ports`: what listens on this machine, which ports runs have claimed, and a free-port
//! allocator.
//!
//! Claims live in the resource registry (`h1 alloc port N --run RUN` records one the same way), so
//! `release` and `gc` free them together with the rest of a run. h1 never kills a process to free
//! a port: it reports who holds it and leaves the decision to the caller.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use anyhow::{Result, bail};
use clap::{Args, Subcommand};

use crate::{resources, session};

#[derive(Debug, Args)]
pub struct PortsArgs {
    #[command(subcommand)]
    command: Option<PortsCommand>,
}

#[derive(Debug, Subcommand)]
enum PortsCommand {
    /// List listening TCP ports, who holds them and which run claimed them (the default).
    List,
    /// Claim a free port for a run and print it.
    Alloc(AllocPortArgs),
    /// Say who holds a port; exit 1 when it is not free.
    Check(CheckPortArgs),
}

#[derive(Debug, Args)]
struct AllocPortArgs {
    /// The run that will own the port.
    #[arg(long, value_name = "RUN")]
    run: String,
    /// Inclusive range to pick from.
    #[arg(long, value_name = "LOW-HIGH", default_value = "3000-3999")]
    range: String,
}

#[derive(Debug, Args)]
struct CheckPortArgs {
    /// The port to look up.
    #[arg(value_name = "PORT")]
    port: u16,
}

pub fn run(args: PortsArgs) -> Result<i32> {
    match args.command.unwrap_or(PortsCommand::List) {
        PortsCommand::List => list(),
        PortsCommand::Alloc(args) => alloc(args),
        PortsCommand::Check(args) => check(args.port),
    }
}

/// Port number to the runs that claimed it, from registry records.
fn claims_in(items: &[resources::Resource]) -> BTreeMap<u16, Vec<String>> {
    let mut map: BTreeMap<u16, Vec<String>> = BTreeMap::new();
    for record in items {
        if record.kind == resources::Kind::Port
            && let Ok(port) = record.value.parse::<u16>()
        {
            map.entry(port).or_default().push(record.run.clone());
        }
    }
    map
}

/// Port claims from a consistent snapshot of the registry.
fn claims() -> Result<BTreeMap<u16, Vec<String>>> {
    Ok(claims_in(&resources::load(&session::session_dir())?))
}

/// The run that already claimed `port`, if it is a different run than `run`. A run claiming its own
/// port again is fine; two runs claiming one port is the collision `h1 alloc port` must refuse.
/// Call it inside the transaction that records the claim, so no other run can claim in between.
pub(crate) fn claimed_by_other(
    items: &[resources::Resource],
    port: u16,
    run: &str,
) -> Option<String> {
    claims_in(items)
        .remove(&port)?
        .into_iter()
        .find(|owner| owner != run)
}

fn parse_range(text: &str) -> Result<RangeInclusive<u16>> {
    let Some((low, high)) = text.split_once('-') else {
        bail!("range {text:?} must look like LOW-HIGH, for example 3000-3999");
    };
    let (Ok(low), Ok(high)) = (low.trim().parse::<u16>(), high.trim().parse::<u16>()) else {
        bail!("range {text:?} must be two port numbers between 1 and 65535");
    };
    if low == 0 || low > high {
        bail!("range {text:?} must start at 1 or more and not end before it starts");
    }
    Ok(low..=high)
}

fn list() -> Result<i32> {
    let listeners = h1_ports::listeners();
    let claims = claims()?;
    let mut shown = 0;
    println!("{:<6} {:<8} {:<16} RUN", "PORT", "PID", "COMMAND");
    for listener in &listeners {
        let run = claims
            .get(&listener.port)
            .map(|runs| runs.join(","))
            .unwrap_or_else(|| "-".to_owned());
        println!(
            "{:<6} {:<8} {:<16} {run}",
            listener.port,
            listener.pid.map_or("-".to_owned(), |pid| pid.to_string()),
            listener.command.as_deref().unwrap_or("-"),
        );
        shown += 1;
    }
    // Claimed but nothing listens yet (or any more): worth seeing, it may be a leaked claim.
    for (port, runs) in &claims {
        if !listeners.iter().any(|listener| listener.port == *port) {
            println!(
                "{:<6} {:<8} {:<16} {} (claimed, no listener)",
                port,
                "-",
                "-",
                runs.join(",")
            );
            shown += 1;
        }
    }
    if shown == 0 {
        println!("no listening ports and no claims");
    }
    Ok(0)
}

fn alloc(args: AllocPortArgs) -> Result<i32> {
    let range = parse_range(&args.range)?;
    // A port is taken when any run claimed it or anything listens on it. The listener list also
    // covers sockets that a plain bind test on 127.0.0.1 would miss (an IPv6-only service).
    // Listeners are read before the lock: they come from the OS, not the registry. The claims are
    // read, the free port chosen and the claim recorded in one transaction, so two allocators can
    // never pick the same port.
    let listening: Vec<u16> = h1_ports::listeners()
        .iter()
        .map(|listener| listener.port)
        .collect();
    let picked = resources::transact(&session::session_dir(), |items| {
        let mut reserved: Vec<u16> = claims_in(items).keys().copied().collect();
        reserved.extend(listening.iter().copied());
        let port = h1_ports::find_free(range.clone(), &reserved);
        if let Some(port) = port {
            resources::claim(items, resources::Kind::Port, &port.to_string(), &args.run);
        }
        Ok(port)
    })?;
    let Some(port) = picked else {
        eprintln!("ports: no free port in {}-{}", range.start(), range.end());
        return Ok(1);
    };
    // Only the number on stdout, so `PORT=$(h1 ports alloc --run r1)` works.
    println!("{port}");
    Ok(0)
}

fn check(port: u16) -> Result<i32> {
    let holder = h1_ports::holder(port);
    let runs = claims()?.remove(&port).unwrap_or_default();
    let mut free = true;
    if let Some(listener) = &holder {
        free = false;
        println!(
            "port {port}: listening, pid {} ({})",
            listener
                .pid
                .map_or("unknown".to_owned(), |pid| pid.to_string()),
            listener.command.as_deref().unwrap_or("unknown"),
        );
    }
    if !runs.is_empty() {
        free = false;
        println!("port {port}: claimed by run {}", runs.join(", "));
    }
    // Where listeners cannot be listed (anything but Linux), a port that cannot be bound is still taken.
    if holder.is_none() && !h1_ports::is_free(port) {
        free = false;
        println!("port {port}: in use (the holder cannot be named on this platform)");
    }
    if free {
        println!("port {port}: free");
    }
    Ok(if free { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::parse_range;

    #[test]
    fn range_parses_and_rejects_nonsense() {
        assert_eq!(parse_range("3000-3999").unwrap(), 3000..=3999);
        assert_eq!(parse_range(" 8080 - 8080 ").unwrap(), 8080..=8080);
        for bad in ["3000", "a-b", "0-10", "9-3", "1-70000", "-5", ""] {
            assert!(parse_range(bad).is_err(), "{bad:?} should be rejected");
        }
    }
}
