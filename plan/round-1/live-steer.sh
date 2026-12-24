# Live: what `h1 send` leaves for the next try. $root set, env.sh sourced, built.
# Written by the lead; the job may not edit it.
t=$(mktemp -d "$root/.wt/live.XXXXXX")
cp "$CARGO_TARGET_DIR/evolve/h1" "$t/h1bin"
mkdir "$t/repo"
git init -q "$t/repo"
cat >"$t/repo/h1.bp" <<'BP'
battleplan 1
env { require = ["MADE_UP_API_KEY"] }
house "shell" { run = ["sh", "-c", "printf '%s' \"$1\" > \"$(mktemp brief.XXXXXX)\"; sleep 60", "agent"] }
production "job" {
  houses  = ["shell"]
  secrets = ["MADE_UP_API_KEY"]
  brief   = "the job"
  done    = "file:never"
}
BP
key=made-up-value-7f3a9c21
h() { (cd "$t/repo" && H1_HOME="$t/home" MADE_UP_API_KEY=$key timeout -k 5 30 "$t/h1bin" "$@" 9>&-); }
trap 'h down >/dev/null 2>&1 || true; rm -rf "$t"' EXIT
briefs() { find "$t/repo" -name 'brief.*' -size +0 | wc -l; }
wait_briefs() { i=0; until [ "$(briefs)" -ge "$1" ]; do i=$((i+1)); [ $i -lt 150 ]; sleep 0.2; done; }
h up h1.bp >/dev/null
wait_briefs 1
h send job-1 "blue $key"
h send --no-enter job-1 zzkeystroke
h send job-1 "use green"
h send job-1 "use green"
h run other -- sleep 60 >/dev/null
h send other "to a plain terminal"
if h send nosuch "lost words" 2>/dev/null; then echo "failed: must not: line 31" >&2; exit 1; fi
h kill job-1
wait_briefs 2
next=$(grep -l 'blue ' "$t"/repo/brief.* | head -1)
grep -q 'blue <secret>' "$next"
if grep -q "$key" "$next"; then echo "failed: must not: line 36" >&2; exit 1; fi
if grep -qE 'zzkeystroke|to a plain terminal|lost words' "$next"; then echo "failed: must not: line 37" >&2; exit 1; fi
test "$(grep -o 'use green' "$next" | wc -l)" -eq 1
