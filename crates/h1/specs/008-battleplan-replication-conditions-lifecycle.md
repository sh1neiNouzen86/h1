# Battleplan: replicas, conditions and lifecycle hooks (P1)

State: **Phase 1 complete** (`count`, `${index}`/`${count}`, static `when` on harnesses; acceptance A and B pass in `crates/h1/tests/replicas_cli.rs`, acceptance G — expanded-session budgeting against `max_sessions` — passes in `crates/h1/tests/budget_cli.rs`). **Phase 2 complete** (lifecycle hooks; C, D, E pass in `crates/h1/tests/hooks_lifecycle.rs`). Phase 3 (update hooks, runtime conditions; F and the feedback part of H) is proposed only.

- [x] Phase 1 done; [x] phase 2 done; [ ] phase 3 not started.

Reference: `crates/h1/docs/battleplan.md`, "Replicas and conditions".

Decisions made while building phase 1, where the text below was open or wrong:

- Stamped labels are always `<name>-<i>`, also for `count = 1`; naming the unstamped block is an error (the generic unknown-harness error), not a special case.
- `${name}`, `${role}` and `${parent}` are **not** existing features, despite what section 1 says; phase 1 does not add them.
- `env.NAME` in a `when` is read at load time, as a string (empty when unset).
- A cap of 1000 harnesses per block, a nesting cap of 64 for blocks and values, and 32 for parentheses, all enforced at parse or load time.
- Team globs are the existing `include`/`exclude`; a team without `members` owns its whole tree, which is how a stamped fleet joins it.
- Phase 2 executes setup (`alloc "port"`, `alloc "worktree"`, `alloc "clone"`, `alloc "tmp"`, `alloc "proc"`, `run`, `release`), mount (`send`, `signal`, `relation`) and unmount (`send`, `signal`, literal text; `release`) in `up`/`down`; any failure in setup, open or mount rolls the run back; acceptance C, D, E pass in `crates/h1/tests/hooks_lifecycle.rs`. Unmount also runs, once per call, for a session `reap` stops as finished or `guard` gives up on. Every step kind above is executed; phase 2 is complete.
- Expanded-session budgeting is done in phase 1 (acceptance G). The 1000-link `extends`/`parent` chains load and cycles print the path (af54c30, 1c2388d); acceptance H chain part is done, feedback-ends part is phase 3 and open. `when` on hook steps is done (static, per replica, `crates/battleplan/tests/hooks_when.rs`). `group` (documented in battleplan.md but missing from the loader until now), `${name}`/`${member}`/`${parent}`/`${role}`, and `count` on `group` are done (`crates/battleplan/tests/groups.rs`). Phase 1 is complete.

## Problem

A `.bp` file describes a team, but one `harness` block is exactly one agent, and a block cannot say "three of these", "only when the plan asks for review", or "do this when it starts, when something changes, and when it stops". Today that is done by copy-pasting blocks and by hand-written scripts around `h1 up`:

| Done by hand today | Cost | Wanted |
|---|---|---|
| Copy a `harness` block per worker, or list names in a `group` | edit the file to change the fleet size; names listed by hand | `count = 3` on one block |
| Comment blocks in and out for a "light" or "full" run | easy to forget, hard to review | `when = var.tier == "full"` |
| `h1 alloc port`, `h1 alloc worktree` typed before `h1 up`, `h1 release` typed after | leaked ports and worktrees when a step is skipped | `setup` allocates, `unmount` releases, always |
| Send the first brief with `h1 send` once the window is up | racy, per-agent glue | `mount` |
| A loop that pokes every lab on a timer to say "the plan changed" | burns tokens on idle labs (the problem `reap` and `guard` exist for) | `update`, run only when the thing it watches changes |
| Ask the agent for a handoff summary, then close it, by hand | handoffs forgotten or half done | `unmount` |

The names follow Vue's component lifecycle on purpose: `setup` before it exists, `mount` once it is live, `update` when what it depends on changes, `unmount` when it goes. `count` and `when` play the part of `v-for` and `v-if`.

## Design rule: expand early, keep the runtime unchanged

Like `prototype` and `group`, these are **extensions to version 1** (no new header version; a file that does not use them is unchanged). Replication and static conditions are resolved when the file is loaded and become plain `harness` blocks, so `check`, `plan`, `preview`, the run manifest and the console need no new concepts. Hooks become steps attached to each expanded harness.

## Control flow: loops, never recursion

Everything that repeats is a loop with an explicit work list and a cap. Nothing in this feature may call itself.

- **Replicas** are a counted loop over `1..=count`.
- **Hooks run in one supervisor loop** over a queue: `while let Some(event) = queue.pop_front()`. What a hook causes (a signal it emits, a state change that follows its `send`) is **enqueued**, never handled by calling back into the handler.
- **No re-entry.** A hook is never started while the same hook of the same harness is running. Events that arrive meanwhile for it coalesce into one pending run.
- **Feedback guard.** Each (harness, hook) may run at most `max_runs` times (default 20) per `window` (default 60s). Past that the hook is suspended, the session keeps running, and the run manifest records `hook update on worker-2 suspended: 20 runs in 60s (signal:plan-changed is re-triggered by its own send)`. This is how a watch that its own hook keeps firing ends, instead of growing without bound.
- **Chains are walked, not recursed into.** `prototype`/`extends` chains and `parent` chains are followed in a loop with a visited set; a cycle is an error that prints the path. Expressions (`when`) are evaluated with an explicit operand and operator stack, and parentheses nest at most 32 deep.
- Existing code to check against this rule: I confirmed direct self-calls in `contains_ref` (`resolve.rs`) and `append_children` (`cli.rs`); `parse_value`, `expr_text` and `json_value` have the same nested-data shape and still need checking. Those walk data, not control flow, so they are not part of this spec, but a hostile file with very deep nesting is a stack hazard: they should get an iterative rewrite or a depth cap in a separate change.

## 1. Replicas: `count`

`count` on a `harness` (or `group`) stamps N harnesses from the same block.

| Key | Type | Meaning |
|---|---|---|
| `count` | integer >= 0, or a reference that resolves to one | how many; 0 stamps none |
| `count_max` | integer | optional guard: more than this is an error at load time |

Labels are `<name>-1` .. `<name>-N`. Available in every template of the block: `${index}` (1-based), `${count}`, plus the existing `${name}` (the stamped label), `${role}`, `${parent}`. A `parent` may name a stamped label directly (`worker-2`) or pair replicas one to one with `parent = "worker-${index}"`; naming the unstamped block (`worker`) as a parent is an error unless `count = 1`, with the message listing the labels that exist. `team` globs (`worker-*`) work unchanged.

A label collision with another harness or group is an error naming both blocks, as for `group` today. The expansion is counted against the run budget: a plan whose total sessions exceed `max_sessions` is refused before anything opens.

## 2. Conditions: `when`

`when` takes a boolean expression and may appear on a `harness`, a `group`, a hook, or a single hook step.

Expression forms (deliberately small): a boolean reference (`var.review`, `env.CI`), `!` negation, `==` and `!=` between references, strings and numbers, `<`, `<=`, `>`, `>=` between numbers, and `&&` / `||` with parentheses. No functions, no loops, no assignment.

Two evaluation times, never mixed in one expression:

- **Static** (on `harness`, `group`, and hook steps that read only `var`, `env`, `index`, `count`): evaluated at load time. A false `when` on a harness removes it, and everything that names it as `parent` or `team` member reports a clear error unless that block is also conditional on the same expression.
- **Runtime** (hook steps only, reading `state.<harness>` and `signal.<name>`): evaluated by whoever runs the hook, at the moment it fires.

## 3. Lifecycle hooks

Blocks inside `harness`, `group` or `prototype`. Each holds steps; a step may carry `when`. Hooks of a prototype and its consumer merge like `open`: the consumer's hook replaces the prototype's hook of the same name.

```battleplan
prototype "worker" {
  kind  = "h1"
  role  = "worker"
  model = "muse"

  setup {
    alloc "port"     { range = "46000-46999"  env = "HTTP_PORT" }
    alloc "worktree" { path  = "${defaults.worktree_root}/${name}" }
  }
  open {
    command = ["pi", "--provider", "muse", "--model", "muse", "--no-session"]
    cwd     = "${defaults.worktree_root}/${name}"
  }
  mount {
    send { text = "You are ${name}, ${index} of ${count}. Start from BRIEF.md." }
    signal { emit = "ready" }
  }
  update {
    watch = ["signal:plan-changed"]
    send  { text = "The plan changed: re-read PLAN.md before your next step." }
  }
  unmount {
    send { text = "Write HANDOFF.md with what is done and what is not, then stop."  wait = "quiet"  timeout = "60s" }
  }
}

harness "worker" {
  prototype = "worker"
  parent    = "lead"
  count     = var.workers
  when      = var.workers > 0
}

harness "reviewer" {
  prototype = "reviewer"
  parent    = "worker-${index}"
  count     = var.workers
  when      = var.tier == "full"
}
```

| Hook | Runs | Failure |
|---|---|---|
| `setup` | once per stamped harness, before `open`, parents first | the harness is not opened, the error names the step, its subtree is skipped, resources already allocated are released |
| `mount` | once, when the session is up and its host answers | the run is rolled back: opened sessions stop and the run's claims are released (decided in phase 2; a session must not stay up holding a port) |
| `update` | each time a `watch` source changes, never on a timer | a failing step is logged and does not stop the session |
| `unmount` | on `h1 down`, on `reap` of a finished session, and when `guard` gives up | never blocks cleanup: after `timeout` the steps are abandoned and the release still runs |

Step kinds: `alloc` (worktree, clone, tmp, port, proc: the existing resource kinds, recorded for the run), `run` (a command executed by h1 on the host, not inside the agent), `send` (type text into the session, `wait` and `timeout` optional), `signal` (emit a signal), `relation` (add one), `release`. Allocations made in `setup` are recorded under the run and are **always** released at `unmount` or by `gc`, even if no `release` step is written. A port allocated by `alloc "port"` is exported to the session's environment under the name given by `env`.

`watch` sources reuse what h1 already emits: `signal:<name>`, `state:<harness>=<asking|stalled|finished|failed>`, `file:<path>` (changed), `var:<name>` (changed by a re-run of `up` with new `--var` values).

Secrets are never written into steps: a step that needs one uses `${vault.NAME.KEY}` and it goes through the environment of the step, never its command line, exactly as `open.env` does.

## Open decisions

1. **Who runs `update`?** h1 has no daemon today (a hub lives and dies with its session host). The loop rule above implies one supervisor loop: option (a), `h1 up` stays in the foreground as that loop whenever any `update` hook exists. The alternatives are (b) each session host runs its own hooks, which means one loop per session and no shared guard, and (c) `update` is out of scope for the first release. Written here as (a); change it if you disagree.
2. **Whether runtime `when` ships in the first release** or only static conditions.

## Phases

1. `count`, `${index}`/`${count}`, static `when` on harnesses: loader expansion only.
2. `setup`, `mount`, `unmount` with the step kinds above, wired into `up` and `down`.
3. `update` and runtime conditions (needs decision 1).

## Acceptance criteria

Tested end to end, with the real binary in isolated `H1_DIR` and `H1_CONFIG_DIR`, not by unit tests of each rule:

- A. **Fleet size from one block.** `h1 up` with `count = var.workers` opens exactly that many sessions for `--var workers=1`, `3`, and `0`; `h1 plan` and `h1 preview` list the same labels; `reviewer` pairs with `worker-${index}`.
- B. **Condition.** The same file with `--var tier=lite` opens no reviewer; a block that names the removed reviewer as `parent` fails `check` with a message naming the condition.
- C. **Full lifecycle.** For one replicated worker: `setup` allocated a port and a worktree before the session existed; the session saw `HTTP_PORT`; `mount` text arrived after the session was up; `unmount` ran on `h1 down`; afterwards no session, no process, no registry record, no worktree remain.
- D. **Cleanup on failure.** A `setup` step that fails on the second replica leaves nothing allocated for any replica of that run.
- E. **No leak.** No secret value or passphrase appears in any manifest, argv, plan or preview output, with hooks in use.
- F. **Update without polling** (phase 3): emitting the watched signal produces exactly one `send` per watching session and no traffic while nothing changes.
- G. **Budget.** A plan whose expansion exceeds `max_sessions` is refused before any session opens.
- H. **Feedback ends.** A hook whose `send` re-triggers its own `watch` runs at most `max_runs` times per `window`, then is suspended with the message above, while the session keeps running. A 1000-link `extends` chain and a 1000-link `parent` chain load without a stack overflow, and a cycle reports its path.
