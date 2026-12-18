//! Host-side event source and relation handling (wire contract: `wire.rs`).
//!
//! `start` runs a thread inside the host that watches the hosted program's own screen state in
//! memory (no files) and turns changes into events. `finish` is called once when the program has
//! ended: it raises `exited`, releases the relations over the peers' sockets and raises `closed`.
//! `relation_op` answers the relation requests that arrive on the control socket.

use std::sync::mpsc;

use super::*;
use crate::control::HostShared;
use crate::state::{self, State};
use crate::wire::{Edge, EventKind, RelationKind, Request, Response};

/// Quiet this long (not asking) is `idle`; quiet this long is `stalled` (same as `h1 list`).
const IDLE_MS: u64 = 1500;
const STALLED_MS: u64 = 8000;
const TICK: Duration = Duration::from_millis(150);
/// How long a closing host waits for its peers to take the release.
const RELEASE_WAIT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Observed {
    Working,
    Idle,
    Asking,
    Stalled,
}

fn observe(screen: &str, quiet_ms: u64) -> Observed {
    match state::classify(screen, quiet_ms, STALLED_MS) {
        State::Asking => Observed::Asking,
        State::Stalled => Observed::Stalled,
        _ if quiet_ms >= IDLE_MS => Observed::Idle,
        _ => Observed::Working,
    }
}

fn kind_of(observed: Observed) -> Option<EventKind> {
    match observed {
        Observed::Working => Some(EventKind::Working),
        Observed::Idle => Some(EventKind::Idle),
        Observed::Asking => Some(EventKind::Asking),
        Observed::Stalled => Some(EventKind::Stalled),
    }
}

fn app_name(shared: &HostShared) -> String {
    shared.info.name.clone().unwrap_or_else(|| "-".to_owned())
}

fn inject_nudge(shared: &Arc<HostShared>, message: &str) {
    let mut payload = crate::commands::wrap_bracketed_paste(message);
    payload.push(0x0d);
    if let Ok(mut w) = shared.writer.lock() {
        let _ = w.write_all(&payload);
        let _ = w.flush();
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_guard(
    shared: &Arc<HostShared>,
    app: &str,
    screen: &str,
    quiet_ms: u64,
    baseline_edit: Option<SystemTime>,
    soft_fired: &mut bool,
    hard_fired: &mut bool,
    last_edit_scan: &mut Instant,
    cached_has_diff: &mut bool,
) {
    let Some(cfg) = shared.guard_config.lock().unwrap().clone() else {
        return;
    };
    let ctx_pct = state::extract_ctx_pct(screen);
    if let Some(pct) = ctx_pct {
        shared.guard_runtime.lock().unwrap().last_ctx_pct = Some(pct);
    }
    if last_edit_scan.elapsed() >= Duration::from_millis(250) {
        *last_edit_scan = Instant::now();
        if let Some(cwd) = shared.info.cwd.as_deref() {
            let newest = crate::lifecycle::newest_edit(Path::new(cwd), 5000);
            *cached_has_diff = match (newest, baseline_edit) {
                (Some(now_t), Some(base_t)) => now_t > base_t,
                (Some(_), None) => true,
                _ => false,
            };
        }
    }
    let has_diff = *cached_has_diff;
    let uptime_ms = shared.started.elapsed().as_millis() as u64;

    if let (Some(pct), Some(soft)) = (ctx_pct, cfg.soft_ctx_pct)
        && pct < (soft - 10.0).max(0.0)
    {
        *soft_fired = false;
        *hard_fired = false;
    }

    let hard_reason = if let (Some(pct), Some(max_ctx)) = (ctx_pct, cfg.max_ctx_pct)
        && pct >= max_ctx
    {
        Some(format!("ctx {pct:.1}% >= max_ctx_pct {max_ctx:.1}%"))
    } else if let Some(spin_ms) = cfg.spin_limit_ms
        && !has_diff
        && uptime_ms >= spin_ms
        && quiet_ms < 60_000
    {
        Some(format!(
            "zero file edits for {uptime_ms}ms >= spin_limit_ms {spin_ms}ms"
        ))
    } else if let Some(stall_ms) = cfg.stall_limit_ms
        && quiet_ms >= stall_ms
        && h1_reap::has_open_todo(screen)
    {
        Some(format!("quiet {quiet_ms}ms >= stall_limit_ms {stall_ms}ms"))
    } else {
        None
    };

    if let Some(reason) = hard_reason
        && !*hard_fired
    {
        *hard_fired = true;
        let max_restarts = cfg.max_restarts.unwrap_or(3);
        let (failover_count, next_model) = {
            let mut rt = shared.guard_runtime.lock().unwrap();
            let idx = rt.failovers as usize;
            rt.failovers = rt.failovers.saturating_add(1);
            rt.last_breach = Some(reason.clone());
            let model = cfg.fallback_models.get(idx).cloned();
            if let Some(ref m) = model {
                rt.active_model = Some(m.clone());
            }
            (rt.failovers, model)
        };
        shared.emit_event(
            app,
            EventKind::CtxHigh,
            Some(json!({
                "level": "hard",
                "reason": reason,
                "ctx_pct": ctx_pct,
                "on_breach": cfg.on_breach,
            })),
        );
        shared.emit_event(
            app,
            EventKind::GuardFailover,
            Some(json!({
                "reason": reason,
                "action": cfg.on_breach,
                "attempt": failover_count,
                "max_restarts": max_restarts,
                "next_model": next_model,
            })),
        );
        match cfg.on_breach.as_str() {
            "nudge" => {
                let msg = cfg.nudge_text.as_deref().unwrap_or(
                    "[h1 guard] Hard threshold reached: immediately write pending edits to disk and summarize checkpoint.",
                );
                inject_nudge(shared, msg);
            }
            "failover" => {
                if let Some(model) = next_model {
                    let cmd = format!("/model {model}");
                    inject_nudge(shared, &cmd);
                } else if failover_count > max_restarts {
                    let _ = control::terminate_session(shared, false, 500);
                } else {
                    let app_owned = app.to_owned();
                    thread::spawn(move || {
                        let _ = crate::commands::auto_rearm(&app_owned);
                    });
                }
            }
            "renew" => {
                let app_owned = app.to_owned();
                thread::spawn(move || {
                    let _ = crate::commands::auto_rearm(&app_owned);
                });
            }
            "stop" => {
                let _ = control::terminate_session(shared, false, 500);
            }
            _ => {}
        }
        return;
    }

    let soft_reason = if let (Some(pct), Some(soft_ctx)) = (ctx_pct, cfg.soft_ctx_pct)
        && pct >= soft_ctx
        && !has_diff
    {
        Some(format!(
            "ctx {pct:.1}% >= soft_ctx_pct {soft_ctx:.1}% with 0 file edits"
        ))
    } else if let Some(zero_ms) = cfg.zero_diff_limit_ms
        && !has_diff
        && uptime_ms >= zero_ms
    {
        Some(format!(
            "0 file edits for {uptime_ms}ms >= zero_diff_limit_ms {zero_ms}ms"
        ))
    } else {
        None
    };

    if let Some(reason) = soft_reason
        && !*soft_fired
    {
        *soft_fired = true;
        {
            let mut rt = shared.guard_runtime.lock().unwrap();
            rt.soft_nudges = rt.soft_nudges.saturating_add(1);
            rt.last_breach = Some(reason.clone());
        }
        shared.emit_event(
            app,
            EventKind::CtxHigh,
            Some(json!({
                "level": "soft",
                "reason": reason,
                "ctx_pct": ctx_pct,
                "has_diff": has_diff,
            })),
        );
        shared.emit_event(
            app,
            EventKind::GuardNudge,
            Some(json!({
                "reason": reason,
                "ctx_pct": ctx_pct,
            })),
        );
        let msg = cfg.nudge_text.as_deref().unwrap_or(
            "[h1 guard] Context pressure / zero-diff spin detected: stop exploring and write concrete code edits to disk now.",
        );
        inject_nudge(shared, msg);
    }
}

pub(crate) fn start(shared: &Arc<HostShared>) {
    let shared = shared.clone();
    thread::spawn(move || {
        let app = app_name(&shared);
        shared.emit_event(
            &app,
            EventKind::Started,
            Some(json!({ "pid": shared.info.pid, "child_pid": shared.child_pid })),
        );
        let baseline_edit = shared
            .info
            .cwd
            .as_deref()
            .and_then(|cwd| crate::lifecycle::newest_edit(Path::new(cwd), 5000));
        let mut current = Observed::Working;
        let mut done_emitted = false;
        let mut soft_fired = false;
        let mut hard_fired = false;
        let mut last_edit_scan = Instant::now() - Duration::from_secs(1);
        let mut cached_has_diff = false;
        let (lock, cvar) = &*shared.output_notify;
        let mut seq = *lock.lock().unwrap();
        while !shared.stopped.load(Ordering::Acquire) && shared.exit_code().is_none() {
            {
                let guard = lock.lock().unwrap();
                if *guard == seq {
                    let (guard, _) = cvar.wait_timeout(guard, TICK).unwrap();
                    seq = *guard;
                } else {
                    seq = *guard;
                }
            }
            if shared.stopped.load(Ordering::Acquire) || shared.exit_code().is_some() {
                break;
            }
            let screen = shared.parser.lock().unwrap().screen().contents();
            let quiet_ms = shared.quiet_ms();
            let next = observe(&screen, quiet_ms);
            if next != current {
                current = next;
                if let Some(kind) = kind_of(next) {
                    let detail =
                        state::extract_ctx_pct(&screen).map(|pct| json!({ "ctx_pct": pct }));
                    shared.emit_event(&app, kind, detail);
                }
            }
            if !done_emitted
                && h1_reap::log_says_done(&state::tail_lines(&screen, 10))
                && !h1_reap::has_open_todo(&screen)
            {
                done_emitted = true;
                shared.emit_event(&app, EventKind::Done, None);
            }
            evaluate_guard(
                &shared,
                &app,
                &screen,
                quiet_ms,
                baseline_edit,
                &mut soft_fired,
                &mut hard_fired,
                &mut last_edit_scan,
                &mut cached_has_diff,
            );
        }
    });
}

/// The program ended with `code`: tell subscribers and release every relation.
pub(crate) fn finish(shared: &Arc<HostShared>, code: i32) {
    let app = app_name(shared);
    shared.emit_event(&app, EventKind::Exited, Some(json!({ "exit_code": code })));
    let peers: Vec<String> = shared
        .hub
        .edges()
        .into_iter()
        .map(|edge| if edge.from == app { edge.to } else { edge.from })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let (done, waiting) = mpsc::channel();
    for peer in &peers {
        let done = done.clone();
        let peer = peer.clone();
        let app = app.clone();
        thread::spawn(move || {
            if let Ok(socket) = session::socket_for(&peer) {
                let value = serde_json::to_value(Request::RelationRelease { app }).unwrap();
                let _ = request(&socket, value);
            }
            let _ = done.send(());
        });
    }
    let deadline = Instant::now() + RELEASE_WAIT;
    for _ in &peers {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if waiting.recv_timeout(left).is_err() {
            break;
        }
    }
    shared.hub.take_edges_involving(&app);
    shared.emit_event(&app, EventKind::Closed, None);
}

fn plain(error: Option<String>) -> Value {
    crate::control::response_value(Response::Plain {
        ok: error.is_none(),
        error,
    })
}

/// An edge is sent to its `from` host, which mirrors it to the `to` host with `mirror: true`.
fn check_edge(me: &str, edge: &Edge, mirror: bool) -> std::result::Result<String, String> {
    if edge.from == edge.to {
        return Err("an app cannot relate to itself".to_owned());
    }
    let (mine, peer) = if mirror {
        (&edge.to, &edge.from)
    } else {
        (&edge.from, &edge.to)
    };
    if me != mine {
        return Err(format!("edge must be sent to {mine}, this host is {me}"));
    }
    Ok(peer.clone())
}

fn send_peer(peer: &str, request_value: Request) -> Result<()> {
    let socket = session::socket_for(peer)?;
    request(&socket, serde_json::to_value(request_value)?)
        .map(|_| ())
        .with_context(|| format!("peer {peer} is not reachable"))
}

pub(crate) fn relation_op(shared: &Arc<HostShared>, request_op: Request) -> Value {
    let me = app_name(shared);
    match request_op {
        Request::RelationAdd { edge, mirror } => {
            let peer = match check_edge(&me, &edge, mirror) {
                Ok(peer) => peer,
                Err(error) => return plain(Some(error)),
            };
            let added = shared.hub.add_edge(edge.clone());
            if !mirror
                && let Err(error) = send_peer(
                    &peer,
                    Request::RelationAdd {
                        edge: edge.clone(),
                        mirror: true,
                    },
                )
            {
                if added {
                    shared.hub.remove_edge(&edge);
                }
                return plain(Some(format!("{error:#}")));
            }
            plain(None)
        }
        Request::RelationRemove { edge, mirror } => {
            let peer = match check_edge(&me, &edge, mirror) {
                Ok(peer) => peer,
                Err(error) => return plain(Some(error)),
            };
            shared.hub.remove_edge(&edge);
            if !mirror {
                // The other end may be gone already; the local edge is removed either way.
                let _ = send_peer(&peer, Request::RelationRemove { edge, mirror: true });
            }
            plain(None)
        }
        Request::RelationList => crate::control::response_value(Response::Edges {
            ok: true,
            edges: shared.hub.edges(),
        }),
        Request::RelationRelease { app } => {
            for edge in shared.hub.take_edges_involving(&app) {
                let role = if edge.from == app { "from" } else { "to" };
                shared.hub.emit_event(
                    &me,
                    EventKind::RelationEnded,
                    Some(json!({ "ended": app, "relation": edge.kind, "role": role })),
                );
                // A parent ended: a child with a cascade edge ends with it.
                if edge.kind == RelationKind::Parent && edge.cascade && edge.from == app {
                    let _ = shared.killer.lock().unwrap().kill();
                }
            }
            plain(None)
        }
        _ => plain(Some("not a relation operation".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observe_thresholds_dialogs_and_edge_routing() {
        assert_eq!(observe("$ ", 100), Observed::Working);
        assert_eq!(observe("$ ", 2_000), Observed::Idle);
        assert_eq!(observe("$ ", 9_000), Observed::Stalled);
        assert_eq!(kind_of(Observed::Working), Some(EventKind::Working));
        assert_eq!(kind_of(Observed::Idle), Some(EventKind::Idle));
        assert_eq!(observe("Proceed? (y/n)", 1_000), Observed::Asking);
        let edge = |from: &str, to: &str| Edge {
            from: from.into(),
            kind: RelationKind::DependsOn,
            to: to.into(),
            cascade: false,
        };
        assert_eq!(check_edge("a", &edge("a", "b"), false), Ok("b".to_owned()));
        assert_eq!(check_edge("b", &edge("a", "b"), true), Ok("a".to_owned()));
        assert!(check_edge("b", &edge("a", "b"), false).is_err());
        assert!(check_edge("a", &edge("a", "a"), false).is_err());
    }
}
