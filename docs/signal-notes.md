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