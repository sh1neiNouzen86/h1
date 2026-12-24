# Fusion Core: merge round 1

- Target: branch evolve/base in the repository root. Merge evolve/r1-barracks, then
  evolve/r1-factory, then evolve/r1-starport (`git merge --no-ff`). Never merge to main.
- Unit 1 owns the merge, conflicts and any break between the three. It may fix such a break in any
  file on the three job lists, in its own commit. Nothing outside those lists.
- Other units only review; they report to unit 1 with `h1 note` and edit nothing.
- Gate: `sh plan/round-1/fusion.check` from the root. Run cargo only as `cargo_` from env.sh,
  under `flock -w 600 -o .wt/lock`. Leave plan/ and .wt/ as they are: the leads commit their own plan files.
