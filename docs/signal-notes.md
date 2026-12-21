# Signal Notes - T121 Findings

## State Computation Locations

- **`crates/h1/src/state.rs`**: Contains `State` enum with `Working, Asking, Stalled, Gone` and `classify(screen, quiet_ms, stalled_ms)` function
- **`crates/h1/src/observe.rs`**: `observe()` function maps `State` -> `Observed` (Working, Idle, Asking, Stalled) using IDLE_MS=1500, STALLED_MS=8000
- **`crates/h1/src/map.rs`**: Uses `state_glyph()` and `classify_facility()` for glyph/quota classification
- **`crates/h1/src/commander.rs`**: `status()` command shows agent status
- **`crates/h1/src/daemon.rs`**: Handles `signal_emit`, `signal_listen` events; daemon status endpoint at 127.0.0.1:7431

## How `h1 signal` Works

- Daemon receives `signal_emit` events with signal name, timestamp, seq number
- `signal_listen` subscribes clients to specific signal names/types
- Signals are delivered via hub: `state.hub.deliver_signal(&signal)`
- Signal contains: name, to, seq, ts_ms

## Current State Flow

1. `observe(screen, quiet_ms)` reads screen contents via `shared.parser.lock().unwrap().screen().contents()`
2. Maps through `state::classify()` to get `State`
3. Maps through `observe()` to get `Observed`
4. Emits events via `shared.emit_event(app, kind, detail)`
5. `h1 status` and `h1 list` read from daemon state

## Key Observations

- **Screen/log guessing is fallback only** - the wrapper process knows state first-hand
- **No explicit signal from wrapper** currently - state inferred from screen silence
- **STALLED_MS=8000** threshold: quiet for 8s = stalled
- **IDLE_MS=1500** threshold: quiet for 1.5s = idle
- State enum: `Working, Asking, Stalled, Gone`
- `classify()` takes (screen, quiet_ms, stalled_ms)
- `observe()` takes (screen, quiet_ms) uses global STALLED_MS
## T121 Step B: wrapper-driven lifecycle (implemented)

- The daemon IS the wrapper: it owns the agent PTY, so it records lifecycle first-hand.
  Events pushed into `crate::track::Track` per session: `Started` (at spawn),
  `Activity` (throttled PTY output, >=250ms), `Exited`/`Killed` (at pump end).
- External hooks/wrappers emit over the existing bus: `h1 signal lifecycle.<agent>`
  with one `LifecycleEvent` as JSON data. The daemon folds these too.
- `session_list` renders ONLY the folded state (`fold::FoldState::name()`);
  sessions with no events stay on the screen heuristic and are marked
  `"lifecycle": false` (inferred). KIA persists a tombstone to
  `$H1_DIR/tombstones/<name>.json` (`crate::tombstone`).
- Turn events: pi/claude/codex/opencode hooks are NOT wired yet; PTY activity
  is the fallback signal for all agents today.
- Current behaviour (documented, not changed): trackers live in daemon memory;
  if the H1 daemon dies, folded state resets (tombstones survive). Agent
  survival across an H1 restart is out of scope per brief.
- `host-gone` (pid gone + socket closed on 2 polls) is modelled in `fold::fold`
  but not yet driven by a poller; daemon-death detection is a follow-up.

## T121 Step C: scope gap (what already works vs missing)

Works today: `h1 open` reuses a running daemon (`daemon::is_running()` +
`open_session_via_daemon`) and refuses a live duplicate name; sockets/registry
resolve via `session::session_dir()` (H1_DIR env or fallback chain).
Missing (the only gap to close):
1. `scope_key()`: H1_SCOPE env -> git toplevel -> cwd (one small function).
2. Per-scope session dir: `<base>/scopes/<hash(key)>` so each scope gets its
   own socket/pidfile/lock -> one H1 instance per scope for free.
3. No autostart anywhere today (out of scope unless needed; NEEDS logged).
