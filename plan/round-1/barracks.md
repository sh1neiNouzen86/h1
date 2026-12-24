# Barracks: steering and status survive a respawn

## Goal
Two faults seen in live runs:
1. A respawned unit loses what was sent to it with `h1 send`.
2. A unit's status note can be left over from the previous try.

## Expected output
- Text sent to a running unit's terminal is kept at the unit's post and appears in the brief of
  the next try (the existing notes mechanism, `Notes` / `h1 note`, is the natural place).
  Secrets are masked as in `note`. Sends to non-unit terminals behave as before.
- A new try starts with no status note from the previous one: clear `Unit.note` (the why/status
  string) on respawn. Do NOT clear the `Notes` file: steering text kept there must survive into
  the next brief, which is the point of the first bullet. The two stores are distinct.
- `tests/steer.rs` with `send_survives_respawn` and `respawn_clears_stale_note`; both fail on b5d0f3b.
- One commit or a few small ones.

## Rules for kept text (the live proof, plan/round-1/live-steer.sh, checks them)
- Only a send that presses Enter is kept. The canvas types through "send" one keystroke at a
  time without Enter; keeping those would push the job's real notes out. 09d693e does this wrong.
- The same text already in the notes is not added again.
- A failed send and a send to a non-unit terminal keep nothing and behave as on b5d0f3b.
- Listed secrets are masked. Size and lifetime stay those of `Notes` (600 per line, 4000 in all,
  set aside when the job is done): add no other store.
Frozen for Factory: the replies of "ping" and "state" keep their shape.

## Files
src/units.rs, src/daemon.rs (the "send" handler only), tests/steer.rs.

## What to use
`fn brief`, `fn notes`, `fn note`, `fn spawn` in src/units.rs; "send" in src/daemon.rs;
tests/engine.rs for how units are driven in tests (read only; it must stay passing).

## Where to work
All three jobs run at once, so each has its own worktree. From the repository root, once
(if `.wt/barracks` exists, reuse it):

    git worktree add .wt/barracks -b evolve/r1-barracks b5d0f3b

Edit and commit only inside `.wt/barracks`. The check (run from the repository root:
`sh plan/round-1/barracks.check`) requires a clean, committed worktree.

## Build
From the repository root; `cargo_` comes from env.sh and uses this round's own build profile:

    ( cd .wt/barracks && flock -w 600 -o ../lock sh -c '. ../../plan/round-1/env.sh && find src crates tests -name "*.rs" -exec touch {} + && cargo_ test -q' )
Unset H1_UNIT, H1_SCOPE and H1_HOME for tests. Disk (~8 GB) and memory (~2 GB) are tight.

## Off limits
Any file not listed under "Files". plan/. Transfer work (src/transfer.rs, wt-p8b). Push, merge
(Fusion Core merges), docker, co-author or agent lines in commits, deleting what you did not
create, other runs' units. Stop every daemon you start (`h1 down` on your temporary scope).

Never run cargo outside that lock. `plan/round-1/env.sh` lists what a test scope must unset.

## Done
The check also fails on any file outside "Files", on merge commits and on co-author lines.
When `sh plan/round-1/barracks.check` passes, run `h1 done` and stop.
