# Specifications

Specs are ordered by filename. Work on the lowest-numbered unfinished spec first.

| Priority | Spec | State |
|---|---|---|
| P0 | [000-problem-and-order.md](000-problem-and-order.md) | Active |
| P0 | [001-interactive-proxy.md](001-interactive-proxy.md) | Complete |
| P1 | [002-agent-scenarios.md](002-agent-scenarios.md) | Proposed |
| Evidence | [003-pi-tui-smoke-test.md](003-pi-tui-smoke-test.md) | Passed |
| P0 | [004-headless-interactive-control.md](004-headless-interactive-control.md) | Complete |
| Ops | [005-local-lifecycle.md](005-local-lifecycle.md) | Verified (Linux in Docker, Windows native) |
| P0 | [006-cross-platform.md](006-cross-platform.md) | Verified on Windows (GNU locally, MSVC in CI), Linux (Docker and CI) and macOS (CI) |
| P0 | [007-session-commands.md](007-session-commands.md) | Implemented; verified on Windows (native tests), type-checked and linted for Linux and macOS (CI to run them) |
| P1 | [008-battleplan-replication-conditions-lifecycle.md](008-battleplan-replication-conditions-lifecycle.md) | Phase 1 complete (group, count on group, step when included) — A and B in `replicas_cli.rs`, G in `budget_cli.rs`, H chain part done (1000-link `extends`/`parent` chains load, cycles print the path; af54c30, 1c2388d); phase 2 hooks run in up/down (C, D, E pass in `hooks_lifecycle.rs`; clone/proc alloc, release steps and reap/guard unmount open); F, H feedback-ends (phase 3) open |

A spec is complete only when all acceptance criteria are covered by automated tests or explicitly marked as manual checks.
