# Delegation tools (used on 2026-11-30 to run Pi/muse helpers through h1)

Hand-written scripts. `cov.py` keeps its profiles under `$COV_SCRATCH` (default: a temp directory). `spawn.sh` finds its briefs next to itself (override with `BRIEFS=DIR` or pass an absolute path).

- `spawn.sh NAME BRIEF.md` starts one interactive Pi/muse helper, hosted by h1, silently on Hyprland workspace 4.
- `keepalive.sh` is a supervisor loop (run it as a Monitor): nudges stalled `muse-*` sessions, reports FINISHED, ASKING and gone.
  It is a prototype of the planned `h1 guard`; it cannot tell a stalled helper from one spinning in its todo tool.
- `cov.py all|lib PKG|diff A B` measures production-line coverage (lines above each file's `#[cfg(test)]`), needs system llvm-cov/llvm-profdata matching rustc's LLVM.
- `brief5-flow-*.md` are the unfinished scenario-test briefs (real first-time setup, port ranges).
