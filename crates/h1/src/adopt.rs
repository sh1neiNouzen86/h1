//! `h1 adopt` / `h1 attach --agent`: adopt a running foreign agent into h1.
//!
//! A foreign process has no h1 PTY, so adoption resumes its session inside a
//! new h1 session via `commands::open`. The original process is never killed
//! or signalled. An agent that is already hosted by h1 is simply attached to.

use super::*;

/// The command that resumes `rec`'s session in a new process of the same kind.
pub(crate) fn resume_command(rec: &agents::AgentRec) -> Result<Vec<OsString>> {
    match rec.kind.as_deref() {
        Some("claude") => match &rec.session_id {
            Some(id) => Ok(vec!["claude".into(), "--resume".into(), id.into()]),
            None => Err(anyhow!(
                "claude session {} has no recorded session id; cannot adopt",
                rec.pid
                    .map(|pid| pid.to_string())
                    .or_else(|| rec.name.clone())
                    .unwrap_or_else(|| "unknown".into())
            )),
        },
        Some("pi") => Ok(match &rec.session_id {
            Some(id) => vec!["pi".into(), "--session".into(), id.into()],
            None => vec!["pi".into(), "--continue".into()],
        }),
        Some("opencode") => Ok(match &rec.session_id {
            Some(id) => vec!["opencode".into(), "--session".into(), id.into()],
            None => vec!["opencode".into(), "--continue".into()],
        }),
        Some("codex") => Ok(match &rec.session_id {
            Some(id) => vec!["codex".into(), "resume".into(), id.into()],
            None => vec!["codex".into(), "resume".into(), "--last".into()],
        }),
        Some("agy") => Ok(match &rec.session_id {
            Some(id) => vec!["agy".into(), "--resume".into(), id.into()],
            None => vec!["agy".into(), "--continue".into()],
        }),
        Some("droid") => Ok(match &rec.session_id {
            Some(id) => vec!["droid".into(), "--resume".into(), id.into()],
            None => vec!["droid".into(), "--continue".into()],
        }),
        other => Err(anyhow!(
            "{} cannot be adopted: only claude, pi, opencode, codex, agy and droid support resume",
            other.unwrap_or("unknown")
        )),
    }
}

/// Find the scan record for `target`: all-digits is a pid, anything else is an
/// exact name match.
pub(crate) fn find_target<'a>(
    records: &'a [agents::AgentRec],
    target: &str,
) -> Result<&'a agents::AgentRec> {
    if !target.is_empty() && target.bytes().all(|byte| byte.is_ascii_digit()) {
        let pid: u64 = target.parse().unwrap_or(u64::MAX);
        return records
            .iter()
            .find(|rec| rec.pid == Some(pid))
            .ok_or_else(|| anyhow!("no running agent matches {target}"));
    }
    let matches: Vec<&agents::AgentRec> = records
        .iter()
        .filter(|rec| rec.name.as_deref() == Some(target))
        .collect();
    match matches.len() {
        0 => Err(anyhow!("no running agent matches {target}")),
        1 => Ok(matches[0]),
        _ => Err(anyhow!(
            "multiple running agents named {target} (pids {}); use a pid to pick one",
            matches
                .iter()
                .map(|rec| rec
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "unknown".into()))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Adopt the agent named by `target` (pid or name). `name` overrides the new
/// session's name; `detached` hosts it in the background instead of attaching.
/// When `bridge` is true, or when sending a message to an unhosted standalone window,
/// we bridge to its live desktop window (Hyprland/Wayland or `bourbon` RPC) without restarting.
pub(crate) fn run(
    target: &str,
    name: Option<String>,
    detached: bool,
    bridge: bool,
    bridge_send: Option<&str>,
) -> Result<i32> {
    let records = agents::scan(&agents::ScanOptions {
        probe: true,
        stalled_ms: 8000,
    });
    let rec = find_target(&records, target)?.clone();
    if rec.managed {
        let lab = rec.name.clone().unwrap_or_else(|| target.to_owned());
        if let Some(msg) = bridge_send {
            let socket = session::socket_for(&lab)?;
            let mut data = msg.as_bytes().to_vec();
            data.push(0x0d);
            request(&socket, json!({ "op": "send", "data": data }))?;
            println!("sent to managed session {lab}");
            return Ok(0);
        }
        println!("{lab} is already hosted by h1");
        return attach(AttachArgs {
            connection: SocketArgs {
                socket: None,
                name: Some(lab),
            },
            interval_ms: 100,
            terminal: None,
            agent: None,
        });
    }
    if bridge || bridge_send.is_some() {
        return bridge_standalone_window(&rec, bridge_send);
    }
    let command = resume_command(&rec)?;
    let kind = rec.kind.clone().unwrap_or_else(|| "agent".into());
    let session_name = name.unwrap_or_else(|| format!("adopt-{kind}-{}", rec.pid.unwrap_or(0)));
    if kind == "claude" {
        println!(
            "the original process is still running; this session resumes its conversation in h1 - exit the original first to avoid two writers"
        );
    } else {
        println!(
            "the original process is still running; this session resumes its conversation in h1"
        );
    }
    commands::open(OpenArgs {
        name: Some(session_name),
        title: None,
        cols: 150,
        rows: 40,
        cwd: rec.cwd.clone().map(PathBuf::from),
        env: Vec::new(),
        record: None,
        detached,
        quick_edit: false,
        terminal: None,
        timeout: 30,
        json: false,
        graph: GraphArgs::default(),
        renew: RenewArgs::default(),
        command,
    })
}

/// Non-restarting fallback for standalone agent windows started outside `h1`:
/// tries Hyprland (`hyprctl` + `wl-copy`/`wtype`) on Wayland Linux, or `bourbon` RPC when
/// bridging a Windows/VM window.
pub(crate) fn bridge_standalone_window(rec: &agents::AgentRec, text: Option<&str>) -> Result<i32> {
    let pid = rec
        .pid
        .ok_or_else(|| anyhow!("standalone agent has no pid"))?;
    let kind = rec.kind.as_deref().unwrap_or("agent");
    // Try Hyprland window discovery by ancestor/descendant PID on Linux Wayland.
    if env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        && let Ok(out) = Command::new("hyprctl").args(["clients", "-j"]).output()
        && out.status.success()
        && let Ok(clients) = serde_json::from_slice::<Vec<Value>>(&out.stdout)
    {
        let matched = clients.iter().find(|c| {
            let win_pid = c.get("pid").and_then(Value::as_u64);
            let title = c
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            win_pid == Some(pid) || title.contains(kind)
        });
        if let Some(client) = matched
            && let Some(addr) = client.get("address").and_then(Value::as_str)
        {
            let _ = Command::new("hyprctl")
                .args(["dispatch", "focuswindow", &format!("address:{addr}")])
                .status();
            if let Some(payload) = text {
                // Deliver via Wayland clipboard + Ctrl-Shift-V or wtype.
                if let Ok(mut child) = Command::new("wl-copy")
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(payload.as_bytes());
                    }
                    let _ = child.wait();
                }
                let _ = Command::new("hyprctl")
                    .args([
                        "dispatch",
                        "sendshortcut",
                        &format!("CTRL SHIFT, V, address:{addr}"),
                    ])
                    .status();
                let _ = Command::new("hyprctl")
                    .args([
                        "dispatch",
                        "sendshortcut",
                        &format!(", Return, address:{addr}"),
                    ])
                    .status();
                println!("bridged message to Hyprland window {addr} ({kind} pid {pid})");
            } else {
                println!("focused Hyprland window {addr} ({kind} pid {pid})");
            }
            return Ok(0);
        }
    }
    // Try bourbon RPC bridge if `bourbon` CLI is installed.
    if Command::new("bourbon").arg("--version").output().is_ok() {
        println!(
            "standalone {kind} (pid {pid}) available for bourbon bridge; run `h1 adopt {pid}` to host in PTY or pass `--send TEXT` on Hyprland"
        );
        return Ok(0);
    }
    Err(anyhow!(
        "no Hyprland window or bourbon bridge found for standalone {kind} (pid {pid}); use `h1 adopt {pid}` to resume inside an h1 PTY"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: Option<&str>, session_id: Option<&str>) -> agents::AgentRec {
        agents::AgentRec {
            kind: kind.map(str::to_owned),
            name: Some("worker".into()),
            pid: Some(42),
            session_id: session_id.map(str::to_owned),
            ..Default::default()
        }
    }

    fn strings(command: Vec<OsString>) -> Vec<String> {
        command
            .iter()
            .map(|part| part.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn resume_command_with_session_id() {
        for (kind, id, expected) in [
            ("claude", "s1", vec!["claude", "--resume", "s1"]),
            ("pi", "s2", vec!["pi", "--session", "s2"]),
            ("opencode", "s3", vec!["opencode", "--session", "s3"]),
            ("codex", "s4", vec!["codex", "resume", "s4"]),
            ("agy", "s5", vec!["agy", "--resume", "s5"]),
            ("droid", "s6", vec!["droid", "--resume", "s6"]),
        ] {
            let got = strings(resume_command(&rec(Some(kind), Some(id))).unwrap());
            let expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
            assert_eq!(got, expected, "case: {kind}");
        }
    }

    #[test]
    fn resume_command_without_session_id() {
        let error = resume_command(&rec(Some("claude"), None))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "claude session 42 has no recorded session id; cannot adopt"
        );
        for (kind, expected) in [
            ("pi", vec!["pi", "--continue"]),
            ("opencode", vec!["opencode", "--continue"]),
            ("codex", vec!["codex", "resume", "--last"]),
            ("agy", vec!["agy", "--continue"]),
            ("droid", vec!["droid", "--continue"]),
        ] {
            let got = strings(resume_command(&rec(Some(kind), None)).unwrap());
            let expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
            assert_eq!(got, expected, "case: {kind}");
        }
    }

    #[test]
    fn adopt_errors_for_unknown_kind() {
        for (kind, expected) in [
            (
                Some("gemini"),
                "gemini cannot be adopted: only claude, pi, opencode, codex, agy and droid support resume",
            ),
            (
                None,
                "unknown cannot be adopted: only claude, pi, opencode, codex, agy and droid support resume",
            ),
        ] {
            let error = resume_command(&rec(kind, Some("s5")))
                .unwrap_err()
                .to_string();
            assert_eq!(error, expected, "case: {kind:?}");
        }
    }
}
