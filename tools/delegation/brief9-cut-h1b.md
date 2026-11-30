You are a careful Rust engineer. Workspace: /home/shin/Projects/h1. TEST CODE ONLY, in the files named below.

YOU MAY EDIT ONLY the final `#[cfg(test)] mod tests { ... }` block of these files, and nothing else (no production code above that block, no other file, no Cargo.toml, no git):
 - /home/shin/Projects/h1/crates/h1/src/console.rs
 - /home/shin/Projects/h1/crates/h1/src/console/preview_view.rs
 - /home/shin/Projects/h1/crates/h1/src/keys.rs
 - /home/shin/Projects/h1/crates/h1/src/doctor.rs
 - /home/shin/Projects/h1/crates/h1/src/lib.rs
Other helpers edit other files at the same time. If a crate fails to build in a file you do not own, wait 30 seconds and retry; never fix it.

GOAL: cut the number of `#[test]` functions in each file to the target below WITHOUT losing a single assertion. The owner wants fewer, denser tests.
TARGETS (now -> at most): console.rs 6 -> 3, preview_view.rs 6 -> 3, keys.rs 5 -> 3, doctor.rs 5 -> 3, lib.rs 6 -> 3.

HOW (skeleton):
 1. List the tests of one file (`grep -n '#\[test\]' -A1 FILE`). Group tests that exercise the same function or the same behaviour.
 2. Merge a group into ONE test function. Prefer a table: `let rows = [(input, expected), ...]; for (input, expected) in rows { assert_eq!(f(input), expected, "{input:?}"); }`. When the old tests have different set-up, make each old body its own `{ ... }` block inside the merged function, preceded by `// was: <old test name>`, with its own variables, so blocks cannot interfere.
 3. Copy every assertion VERBATIM (keep its failure message, and keep each expected value). Never weaken, shorten or delete an assertion. Never change what an assertion checks.
 4. Keep SEPARATE and UNCHANGED any test whose name contains never, must, secret, scrub, leak, redact, mask, panic, regression, or passphrase. Do not merge those and do not count them against the target.
 5. Do not add helper functions that production code could call; helpers stay inside the tests module. Do not delete a helper another remaining test still uses.

DONE WHEN, from /home/shin/Projects/h1:
 - `cargo test -p h1 --lib` passes, and the number of `#[test]` in each file is at or below its target (or you explain why a group could not be merged);
 - for each file, `git show HEAD:<file> | grep -c assert` is no larger than `grep -c assert <file>` (assertions may move or grow, never shrink) and `git diff -U0 -- <file> | grep '^-.*assert'` lines each have an identical `^+` line. Show these checks' output in the report;
 - `git diff --stat` shows only the files named above.

FINAL REPORT: per file, tests before and after, assertion counts before and after, anything you did not merge and why. Then stop.
