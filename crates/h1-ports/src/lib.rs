//! Listening-port discovery and free-port allocation for h1.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::net::TcpListener;

/// Returns true if 127.0.0.1:port can be bound right now.
pub fn is_free(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => {
            drop(listener);
            true
        }
        Err(_) => false,
    }
}

/// Returns the lowest free port in range that is not reserved.
pub fn find_free(range: std::ops::RangeInclusive<u16>, reserved: &[u16]) -> Option<u16> {
    for port in range {
        if reserved.contains(&port) {
            continue;
        }
        if is_free(port) {
            return Some(port);
        }
    }
    None
}

/// A listening TCP port and the process holding it, if known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    /// The local listening port.
    pub port: u16,
    /// The pid holding the socket, if found in /proc.
    pub pid: Option<u32>,
    /// The command name of the holding process, if known.
    pub command: Option<String>,
}

/// Parses /proc/net/tcp or /proc/net/tcp6 text into (port, inode) for LISTEN rows.
pub fn parse_proc_net_tcp(text: &str) -> Vec<(u16, u64)> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if idx == 0 {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        if fields[3] != "0A" {
            continue;
        }
        let Some(port_hex) = fields[1].rsplit(':').next() else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        let Ok(inode) = fields[9].parse::<u64>() else {
            continue;
        };
        out.push((port, inode));
    }
    out
}

/// Returns all listening TCP ports, sorted by port then pid and deduplicated.
pub fn listeners() -> Vec<Listener> {
    #[cfg(target_os = "linux")]
    {
        listeners_linux()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Returns the listener holding the given port, if any.
pub fn holder(port: u16) -> Option<Listener> {
    listeners().into_iter().find(|l| l.port == port)
}

#[cfg(target_os = "linux")]
fn listeners_linux() -> Vec<Listener> {
    let mut rows: Vec<(u16, u64)> = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            rows.extend(parse_proc_net_tcp(&text));
        }
    }
    let inode_to_pid = inode_pid_map();
    let mut out: Vec<Listener> = rows
        .into_iter()
        .map(|(port, inode)| {
            let pid = inode_to_pid.get(&inode).copied();
            let command = pid.and_then(|p| {
                std::fs::read_to_string(format!("/proc/{p}/comm"))
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
            Listener { port, pid, command }
        })
        .collect();
    out.sort_by(|a, b| a.port.cmp(&b.port).then(a.pid.cmp(&b.pid)));
    out.dedup();
    out
}

#[cfg(target_os = "linux")]
fn inode_pid_map() -> HashMap<u64, u32> {
    let mut map = HashMap::new();
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        return map;
    };
    for entry in proc_dir.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let fd_dir = format!("/proc/{pid}/fd");
        let Ok(fds) = std::fs::read_dir(fd_dir) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let target = target.to_string_lossy();
            if let Some(inner) = target
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
                && let Ok(inode) = inner.parse::<u64>()
            {
                map.insert(inode, pid);
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parse_listen_only() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345\n   1: 0100007F:1F91 00000000:0000 01 00000000:00000000 00:00000000 00000000     0        0 99999\n";
        assert_eq!(parse_proc_net_tcp(text), vec![(8080, 12345)]);
    }

    #[test]
    fn is_free_while_bound() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let port = listener.local_addr().expect("local addr").port();
        assert!(!is_free(port));
        drop(listener);
        assert!(is_free(port));
    }

    #[test]
    fn find_free_skips_reserved_and_none_when_taken() {
        // A port that was free a moment ago, so the assertions do not depend on what else
        // happens to be listening on this machine.
        let probe = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let free = probe.local_addr().expect("local addr").port();
        drop(probe);
        assert_eq!(find_free(free..=free, &[free]), None, "reserved is skipped");
        assert_eq!(find_free(free..=free, &[]), Some(free));
        assert_eq!(find_free(free + 1..=free, &[]), None, "empty range");
        assert_eq!(find_free(0..=0, &[]), None, "port 0 is never free");
        // A held port is skipped even when it is not reserved.
        let held = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let taken = held.local_addr().expect("local addr").port();
        assert_eq!(find_free(taken..=taken, &[]), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn holder_finds_current_process() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let port = listener.local_addr().expect("local addr").port();
        let found = holder(port).expect("holder found");
        assert_eq!(found.pid, Some(std::process::id()));
        assert!(found.command.is_some());
        drop(listener);
    }
}
