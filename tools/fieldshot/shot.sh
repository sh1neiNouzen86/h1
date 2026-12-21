#!/bin/sh
# Headless screenshot of the field page with a mock /v1/map.
# usage: shot.sh /path/out.png [port] [wait-ms]
set -e
cd "$(dirname "$0")/../.."
OUT=${1:?output png}
PORT=${2:-8377}
WAIT=${3:-2500}
sh tools/fieldshot/build.sh /tmp/field-index.html
cp /tmp/field-index.html tools/fieldshot/index.html
(cd tools/fieldshot && python3 server.py "$PORT") &
SRV=$!
trap 'kill $SRV 2>/dev/null || true' EXIT INT TERM
sleep 1
chromium --headless --no-sandbox --disable-gpu --hide-scrollbars \
  --window-size=1440,900 --virtual-time-budget="$WAIT" \
  --screenshot="$OUT" "http://127.0.0.1:$PORT/index.html?token=mock" 2>/tmp/fieldshot.err || cat /tmp/fieldshot.err | tail -5
echo "$OUT"