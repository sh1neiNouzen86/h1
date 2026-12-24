# Not in round 1, and who owns it

| Item | Owner |
|---|---|
| Folder trust (top priority) | auto/trust worker, ~/Work/h1-trust |
| Stuck units resolved by H1 | auto/unstick worker, ~/Work/h1-unstick |
| Transfer (p8) | wt-p8b run |
| Merging those three into evolve/base once committed | round 2 lead (Lucia) assigns it |
| `h1 lib` in src/main.rs | round 2 lead |
| Plan-wide quota (p6), usage tracking; check what spawn-one-then-ask/queue still lacks | round 2 lead, rest to round 3 (Jason) |

Round 1 edits src/units.rs, daemon.rs, client.rs and main.rs; later merges of the branches above
may conflict there and must be resolved by whoever merges them.
