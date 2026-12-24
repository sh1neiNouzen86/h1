# Factory: `h1 canvas --all`, one window over every run

## Goal
`h1 canvas` shows one scope only. The owner wants one window covering every running scope.

## Expected output
- `h1 canvas --all [--print]` serves in the foreground until stopped, on 127.0.0.1 only. The first
  line on stdout is `http://127.0.0.1:PORT/#t=TOKEN` (flushed). Without `--print` it also opens the
  browser. The token is fresh and required, as for the daemon's canvas.
- `GET /` returns the page. `POST /v1/all` with header `x-h1-token` returns JSON listing each live
  scope with its path and terminals (names, alive, screen size; screen text as the page needs it).
  A wrong token gets an error. Dead scopes are skipped; no daemon is started by looking.
- The page shows every scope's terminals in one window, grouped by scope. Read-only is enough.
- Daemon tokens never reach the browser or stdout.
- `tests/hub.rs`, a short README paragraph under "The canvas", committed.
- `h1 canvas` without `--all` is unchanged.

## Frozen contracts
- Daemon "ping" returns `{scope, stopping}`; "state" with `screens: true` returns `panes`. Read only.
- In src/lib.rs only add `pub mod hub;`. Starport's binary uses the crate's public API: change no
  existing public signature.
`live-canvas.sh` also checks browser opening, grouping, screen size and token leaks.

## Files
src/hub.rs (new), src/lib.rs, src/main.rs, src/client.rs, src/hub.html (new; not canvas.html,
which the single-scope daemon includes and must stay unchanged),
tests/hub.rs, README.md.

## What to use
Live daemons: the state folders under `scope::home()/scopes/` (see `scope::state_dir`, `Client::find`
in src/client.rs); each daemon's "ping" returns its scope path. Ask daemons through their existing
API (read src/daemon.rs, do not edit it). `tiny_http` is already a dependency; add none.
`sh plan/round-1/live-canvas.sh` is the live proof the check runs.

## Where to work
All three jobs run at once, so each has its own worktree. From the repository root, once
(if `.wt/factory` exists, reuse it):

    git worktree add .wt/factory -b evolve/r1-factory b5d0f3b

Edit and commit only inside `.wt/factory`. The check (run from the repository root:
`sh plan/round-1/factory.check`) requires a clean, committed worktree.

## Build
From the repository root; `cargo_` comes from env.sh and uses this round's own build profile:

    ( cd .wt/factory && flock -w 600 -o ../lock sh -c '. ../../plan/round-1/env.sh && find src crates tests -name "*.rs" -exec touch {} + && cargo_ test -q' )
Unset H1_UNIT, H1_SCOPE and H1_HOME for tests. Disk (~8 GB) and memory (~2 GB) are tight.

## Off limits
Any file not listed under "Files". plan/. Transfer work (src/transfer.rs, wt-p8b). Push, merge
(Fusion Core merges), docker, co-author or agent lines in commits, deleting what you did not
create, other runs' units. Stop every daemon you start (`h1 down` on your temporary scope).

Never run cargo outside that lock. `plan/round-1/env.sh` lists what a test scope must unset.

## Done
The check also fails on any file outside "Files", on merge commits and on co-author lines.
When `sh plan/round-1/factory.check` passes, run `h1 done` and stop.
