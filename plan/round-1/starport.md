# Starport: land the skill library (p5) as `h1-lib`

## Goal
The design asks for one skill registry. Job p5 wrote it and never committed. Land its import step.
`h1 lib` wiring in src/main.rs is NOT part of this job (Factory owns main.rs and lib.rs), so ship
it as its own binary that cargo discovers by itself.

## Expected output
- `src/library.rs`: from ~/Projects/h1-transfer/wt-p5/src/library.rs (read only, copy it), fixed to
  build here.
- `src/bin/h1-lib.rs`: includes it with `#[path = "../library.rs"] mod library;` and uses `h1::...`
  for anything from the crate (if an item is private, do it locally). Commands
  `import [PATH...] [--dry-run]`, `ls`, `show`, `log`, `export NAME|--all DIR`, `verify`; all refused
  when `H1_UNIT` is set. The `LibCmd` code is in `git -C ~/Projects/h1-transfer/wt-p5 diff src/main.rs`.
- `tests/library.rs`, running the built `h1-lib`: nested folders, run bit, symlink, equal and
  differing copies across two agents, a credential-like file left out, export byte for byte,
  originals unchanged.
- Committed.

## Source
The source is now in this repository: branch evolve/r1-starport (97ab152), copied from p5's
uncommitted library.rs (sha256 99890af3ad8485d44e8432c3c833427b8227dc2b15605687380476b8351cd356).
Continue from the branch; do not copy from wt-p5 again, even if it moves.
Wiring `h1 lib` into src/main.rs is owned by the round 2 lead (plan/round-1/deferred.md).

## Files
src/library.rs, src/bin/h1-lib.rs, tests/library.rs.

## What to use
~/Projects/h1-transfer/briefs/BRIEF-p5.md (its rules on never changing originals and on secrets
apply); the design it names, ~/.local/share/h1-jobs/briefs/stores-design.txt, if present. The `git`
program; no new dependencies. Tests and tries use temporary HOME and H1_HOME with made-up skills;
NEVER import from the real home folder.

## Where to work
All three jobs run at once, so each has its own worktree. From the repository root, once
(if `.wt/starport` exists, reuse it):

    git worktree add .wt/starport -b evolve/r1-starport b5d0f3b

Edit and commit only inside `.wt/starport`. The check (run from the repository root:
`sh plan/round-1/starport.check`) requires a clean, committed worktree.

## Build
From the repository root; `cargo_` comes from env.sh and uses this round's own build profile:

    ( cd .wt/starport && flock -w 600 -o ../lock sh -c '. ../../plan/round-1/env.sh && find src crates tests -name "*.rs" -exec touch {} + && cargo_ test -q' )
Unset H1_UNIT, H1_SCOPE and H1_HOME for tests. Disk (~8 GB) and memory (~2 GB) are tight.

## Off limits
Any file not listed under "Files". plan/. Transfer work (src/transfer.rs, wt-p8b). Push, merge
(Fusion Core merges), docker, co-author or agent lines in commits, deleting what you did not
create, other runs' units. Stop every daemon you start (`h1 down` on your temporary scope).

Never run cargo outside that lock. `plan/round-1/env.sh` lists what a test scope must unset.

## Done
The check also fails on any file outside "Files", on merge commits and on co-author lines.
When `sh plan/round-1/starport.check` passes, run `h1 done` and stop.
