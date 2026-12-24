# Live: two scopes, one canvas. $root set, env.sh sourced, built.
# Written by the lead; the job may not edit it.
t=$(mktemp -d "$root/.wt/live.XXXXXX")
cp "$CARGO_TARGET_DIR/evolve/h1" "$t/h1bin"
h1=$t/h1bin
export H1_HOME="$t/home"
mkdir "$t/one" "$t/two" "$t/bin"
# a stand-in browser: records what it was asked to open
printf '#!/bin/sh\nprintf %%s "$1" >"%s"\n' "$t/opened" >"$t/bin/xdg-open"
chmod +x "$t/bin/xdg-open"
hub=
stop_hub() {
    [ -n "$hub" ] || return 0
    kill "$hub" 2>/dev/null || true
    i=0
    while kill -0 "$hub" 2>/dev/null && [ $i -lt 25 ]; do i=$((i+1)); sleep 0.2; done
    kill -9 "$hub" 2>/dev/null || true
    wait "$hub" 2>/dev/null || true
    hub=
}
cleanup() {
    stop_hub
    for s in one two; do H1_SCOPE="$t/$s" timeout -k 5 30 "$h1" down >/dev/null 2>&1 9>&- || true; done
    rm -rf "$t"
}
trap cleanup EXIT
for s in one two; do H1_SCOPE="$t/$s" timeout -k 5 30 "$h1" run "p-$s" -- sleep 120 >/dev/null 9>&-; done
waitfor() { i=0; until grep -q '^http://127.0.0.1:' "$1" 2>/dev/null; do i=$((i+1)); [ $i -lt 50 ]; sleep 0.2; done; }
# without --print the browser is opened on the printed address
H1_SCOPE="$t/one" PATH="$t/bin:$PATH" "$h1" canvas --all >"$t/url0" 9>&- &
hub=$!
waitfor "$t/url0"
waitfor "$t/opened"
test "$(cat "$t/opened")" = "$(head -1 "$t/url0")"
stop_hub
H1_SCOPE="$t/one" "$h1" canvas --all --print >"$t/url" 9>&- &
hub=$!
waitfor "$t/url"
url=$(head -1 "$t/url")
curl -fsS -m 5 "${url%%#*}" >"$t/page"
grep -qi '<html' "$t/page"
curl -fsS -m 10 -X POST -H "x-h1-token: ${url##*#t=}" -d '{}' "${url%%/#*}/v1/all" >"$t/all"
python3 -I - "$t" <<'PY'
import glob, json, sys
t = sys.argv[1]
text = open(t + "/all").read()
scopes = {s["path"].rsplit("/", 1)[-1]: s["terminals"] for s in json.loads(text)["scopes"]}
assert sorted(scopes) == ["one", "two"], sorted(scopes)
for name, terms in scopes.items():
    assert [x["name"] for x in terms] == ["p-" + name], terms
    assert terms[0]["alive"] and terms[0]["cols"] > 0 and terms[0]["rows"] > 0, terms
records = glob.glob(t + "/home/scopes/*/daemon.json")
assert len(records) == 2, records
seen = text + open(t + "/page").read() + open(t + "/url").read()
for record in records:
    assert json.load(open(record))["token"] not in seen, "daemon token leaked"
PY
# a wrong token gets nothing
if curl -fsS -m 5 -X POST -H 'x-h1-token: wrong' -d '{}' "${url%%/#*}/v1/all" >/dev/null 2>&1; then echo "failed: must not: line 59" >&2; exit 1; fi
