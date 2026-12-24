# Shared by the checks. $root is the repository folder.
export PATH="$HOME/.cargo/bin:$PATH" CARGO_TARGET_DIR="$HOME/Projects/h1-rebuild/target" CARGO_BUILD_JOBS=2
unset H1_UNIT H1_UNIT_TOKEN H1_UNIT_URL H1_UNIT_DIR H1_SCOPE H1_HOME H1_PRODUCTION H1_BARE
# Other runs build into this target folder without our lock and overwrite debug/h1.
# Our own profile gives this round its own subfolder: $CARGO_TARGET_DIR/evolve.
export CARGO_PROFILE_EVOLVE_INHERITS=dev CARGO_PROFILE_EVOLVE_DEBUG=0
cargo_() {
    c=$1; shift
    case $c in fmt) ;; *) set -- --profile evolve "$@" ;; esac
    timeout -k 10 900 mise exec zig@0.15.2 -- cargo "$c" "$@" 9>&-
}
# One build at a time: the worktrees share a target folder.
lock() {
    mkdir -p "$root/.wt" && exec 9>"$root/.wt/lock" && flock -w 500 9
    # so cargo never reuses another worktree's build of the same crate
    find src crates tests -name '*.rs' -exec touch {} +
}
# HEAD is b5d0f3b plus this job's own commits: no merges, only the listed files.
only() {
    git merge-base --is-ancestor b5d0f3b HEAD
    test -z "$(git rev-list --merges b5d0f3b..HEAD)"
    if git log --format=%B b5d0f3b..HEAD | grep -qiE 'co-authored-by|generated with'; then echo "failed: must not: line 15" >&2; exit 1; fi
    git diff --name-only --no-renames b5d0f3b HEAD | while read -r f; do
        case " $* " in *" $f "*) ;; *) echo "off limits: $f" >&2; exit 1 ;; esac
    done
}
