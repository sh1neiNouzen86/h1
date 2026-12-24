#!/bin/sh
# Live proof with the real h1 binary and fake agents, in its own scope.
set -eu
cd $(dirname $0)
unset H1_UNIT H1_UNIT_DIR H1_PRODUCTION H1_UNIT_TOKEN H1_UNIT_URL H1_BARE
export H1_HOME=$PWD/run-home
export H1_SCOPE=$PWD
export H1_MIN_FREE_MB=0
rm -rf run-home plan
rm -f order.log proof.bp built-barracks built-factory built-starport merged
tr @ '\042' < proof.bp.tmpl > proof.bp
h1 down >/dev/null 2>&1 || true
h1 up proof.bp
i=0
while [ ! -f plan/round-1/review.md ]; do
  i=$((i+1)); [ $i -lt 150 ] || { echo FAIL leads never wrote files; h1 down; exit 1; }
  sleep 0.2
done
sleep 1
echo '--- order while both leads still reviewing (plan and review files already exist) ---'
cat order.log
if grep -E 'start-(barracks|factory|starport)' order.log; then
  echo 'FAIL a builder started before the leads finished reviewing'
  h1 down; exit 1
fi
echo 'PASS no builder started while the leads were still reviewing'
if ! h1 wait --timeout 60; then
  cat order.log; h1 status || true; h1 down; exit 1
fi
echo '--- final order ---'
cat order.log
h1 status || true
h1 down
python3 - <<'PY'
lines = [l.strip() for l in open('order.log')]
def idx(s): return lines.index(s)
builders = [idx('start-' + n + '-1') for n in ('barracks', 'factory', 'starport')]
assert idx('plan-files-written') < idx('jason-review-finished')
assert idx('review-file-written') < idx('lucia-review-finished')
assert idx('jason-review-finished') < min(builders), lines
assert idx('lucia-review-finished') < min(builders), lines
assert max(builders) < idx('start-fusion_core-1'), lines
print('PASS ordering: both leads finished reviewing before any builder; fusion last')
PY
