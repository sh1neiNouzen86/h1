# Delegation tools (used on 2026-11-30 to run Pi/muse helpers through h1)

Hand-written scripts. `cov.py` keeps its profiles under `$COV_SCRATCH` (default: a temp directory). `spawn.sh` finds its briefs next to itself (override with `BRIEFS=DIR` or pass an absolute path).

- `spawn.sh NAME BRIEF.md` starts one interactive Pi/muse helper, hosted by h1, silently on Hyprland workspace 4.
- `keepalive.sh` is a supervisor loop (run it as a Monitor): nudges stalled `muse-*` sessions, reports FINISHED, ASKING and gone.
  It was a prototype of `h1 guard`; `h1 guard` is now shipped, so keepalive.sh is not the guard. It cannot tell a stalled helper from one spinning in its todo tool.
- `cov.py all|lib PKG|diff A B` measures production-line coverage (lines above each file's `#[cfg(test)]`), needs system llvm-cov/llvm-profdata matching rustc's LLVM.
- `brief-template-cut-tests.md` is the brief that worked for weak helpers: merge tests into tables, keep every assertion, protected tests stay separate (fill in files and targets). Check a helper's diff with the assertion-count and production-unchanged comparison before trusting it.
