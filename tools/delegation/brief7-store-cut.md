You are a careful Rust engineer. Workspace: /home/shin/Projects/h1. ONE file, test code only.

YOU MAY EDIT ONLY: /home/shin/Projects/h1/crates/h1-store/src/lib.rs, and ONLY inside its final `#[cfg(test)] mod tests { ... }` block (it starts near line 285). Do not touch any code above that block, any other file, Cargo.toml, or git. Other helpers work in other files at the same time. If another crate fails to build, wait 30 seconds and retry; never fix it.

GOAL: cut the unit tests of h1-store from 10 functions to exactly 5, WITHOUT losing a single assertion. The owner wants fewer, denser tests, and every security test must survive.

CURRENT 10: round_trip, wrong_passphrase, file_and_dir_modes, create_existing, scope_missing, debug_hides_values, disk_bytes_hide_values, no_leftover_tmp, stale_tmp_is_not_reused, open_missing.

TARGET 5 (keep these names):
 1. wrong_passphrase            - unchanged
 2. file_and_dir_modes          - unchanged
 3. debug_hides_values          - unchanged
 4. disk_bytes_hide_values      - unchanged
 5. store_lifecycle_and_errors  - NEW: merges round_trip, create_existing, scope_missing, open_missing, no_leftover_tmp and stale_tmp_is_not_reused, in that order.

HOW TO MERGE (skeleton): each old test body becomes its own `{ ... }` block inside store_lifecycle_and_errors, preceded by a one-line `// was: <old name>` comment. Every block makes its OWN tempdir and its own variables, so blocks cannot interfere. Copy every assertion VERBATIM, including its failure message. Move shared helper functions/constants the old tests used only if they are still used by the remaining tests; do not delete a helper that something still calls. Do not rename or alter assertion expressions to make them shorter.

DONE WHEN, from /home/shin/Projects/h1:
 - `cargo test -p h1-store` shows exactly 5 tests, all passing;
 - `cargo clippy -p h1-store --all-targets -- -D warnings` is clean;
 - `git diff --stat -- crates/h1-store` shows only src/lib.rs, and `git diff crates/h1-store | grep '^-.*assert'` lines each have a matching `^+.*assert` line (an assertion may move but never disappear). Show me that check's output in the report.

FINAL REPORT: the 5 test names, the output of `cargo test -p h1-store`, the assertion count before (from `git show HEAD:crates/h1-store/src/lib.rs | grep -c 'assert'`) and after (`grep -c assert`), and anything you could not preserve.
