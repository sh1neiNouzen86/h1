# h1 + battleplan: remaining objectives (handoff, 2026-11-30)

STATE  ~/Projects/h1 (cargo workspace: crates/h1, battleplan, h1-ports, h1-store, h1-reap; skills/h1-orchestrator; tools/delegation)
- One commit ("Initial commit"). EVERYTHING since is uncommitted (~58 changed paths). Commit with NO Co-Authored-By / Generated-with trailer.
- Builds clean. Full suite: 382 passed, 0 failed (was 630, with 1 failing). Combined production-line coverage 75.9% (baseline 77.7%).
- Done today: yah -> battleplan (.bp, header "battleplan 1", crate/bin battleplan + bp); graphspec -> battleplan everywhere (module h1::bp_manifest, doc crates/h1/docs/battleplan.md);
  new crates h1-ports / h1-store (age passphrase file, 0600) / h1-reap (verdicts, backoff, budgets; NOT wired); vault provider "store"; `h1 ports`, `h1 secret`;
  H1_STORE_PASSPHRASE stripped from hosted programs; `h1 vault status` fixed for store; spec 008 written (crates/h1/specs/008-*.md).

DEV (priority)
1. Wire `h1 reap` / `h1 guard` to crates/h1-reap (classify, backoff, may_renew, Budget). Supervisor = one queue loop: effects enqueued, re-entry guard, max runs per window. Prototype: tools/delegation/keepalive.sh.
   Lesson: a helper spun in its todo tool for 164K tokens with a "working" screen. Add a "no file edited in N min" spin signal; a stalled-screen check alone misses it.
2. Spec 008 phase 1: `count`, ${index}/${count}, static `when` (loader expansion only). Then setup/mount/unmount hooks, then `update`. Confirm decision: `h1 up` stays in the foreground as the single supervisor loop. RULE: loops with caps, never recursion.
3. Enforce budgets (max_sessions, max_tokens) in plan/up: refuse before opening anything.
4. Ownership audit: per-harness `owns = [globs]` plus `h1 audit` for edits outside scope; `done_when` acceptance command. (Helpers edited outside their scope twice and one made a git worktree against the rules.)
5. Provider failover in guard: muse-proxy returned "Muse communication failed"; retry with backoff, then fall back to another harness/model.
6. Credential store: system-keyring key source next (encrypted file first, keyring is the way to go). De-duplicate store-path logic: cli.rs vault_presence vs vault.rs fetch_store (cli.rs falls back to a relative store.age with no config dir, vault.rs errors). Values sit in memory as plain Strings (no zeroize).
7. Ports: `h1 alloc port N` still lets two runs claim the same port; `h1 ports alloc` is the safe path. Decide whether alloc should refuse or route to it.
8. Canvas UI: Qt Quick/Quickshell (omarchy-make-app skill) over h1's socket protocol; nodes = sessions, edges = relations, third-party nodes.
9. Recursion audit: contains_ref (resolve.rs) and append_children (cli.rs) are self-recursive (confirmed); parse_value, expr_text, json_value unchecked. Depth cap or iterate.
10. Docs not written: crates/h1/README.md sections "Credential store" and "Ports", root README crate lines, and a note that reap/guard logic exists in h1-reap but no command calls it.

TESTS (after dev)
- Owner asked for another third cut. Unit counts now: battleplan 89, h1 87, h1-reap 22, h1-store 10, h1-ports 4; integration ~170. Cut h1-reap to 6, h1-store to 5 (never started), battleplan to ~60, h1 to ~40. Keep every security test (secrets, passphrase, file modes, scrubbing) and every test named regression/never/must-not.
- Coverage lost vs baseline (combined): schema.rs -131 lines, pick.rs -54, resolve.rs -47, plan.rs -36, parser.rs -14. Recover as TABLE ROWS, not new functions (originals: git show HEAD:crates/battleplan/src/<file>). Measure: python3 tools/delegation/cov.py all (edit S= first).
- Unfinished real-scenario tests: crates/h1/tests/flow_credentials.rs and flow_ports.rs (briefs in tools/delegation/). A hand run of the credentials flow worked: secret reached the hosted program, passphrase was unset there, nothing leaked to disk, `h1 down` left nothing behind. `h1 up` needs `h1` on PATH.

HOUSEKEEPING
- CI workflow (.github/workflows/ci.yml, 3 OS) has never run. ~/Projects/agent-toolkit untouched; its lab-gui still reads .yah.
- Delegation: tools/delegation/spawn.sh (interactive Pi/muse on Hyprland workspace 4 via h1), keepalive.sh, cov.py. Muse works on "write this file to this spec", drifts on open-ended jobs: give skeletons, one owner per file.
