#!/bin/sh
# Rebuild the standalone field page (same concat as web.rs FIELD_HTML) for headless shots.
set -e
F=crates/h1/src/field
{ cat $F/page.html; for j in iso terrain buildings unitlogic unitfeed pathing walkable units ui main; do cat $F/$j.js; echo; done; echo '</script></body></html>'; } > "$1"
