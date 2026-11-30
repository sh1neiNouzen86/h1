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
        other => Err(anyhow!(
            "{} cannot be adopted: only claude, pi, opencode and codex support resume",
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
pub(crate) fn run(target: &str, name: Option<String>, detached: bool) -> Result<i32> {
    let records = agents::scan(&agents::ScanOptions {
        probe: true,
        stalled_ms: 8000,
    });
    let rec = find_target(&records, target)?.clone();
    if rec.managed {
        let lab = rec.name.clone().unwrap_or_else(|| target.to_owned());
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
                "gemini cannot be adopted: only claude, pi, opencode and codex support resume",
            ),
            (
                None,
                "unknown cannot be adopted: only claude, pi, opencode and codex support resume",
            ),
        ] {
            let error = resume_command(&rec(kind, Some("s5")))
                .unwrap_err()
                .to_string();
            assert_eq!(error, expected, "case: {kind:?}");
        }
    }
}
