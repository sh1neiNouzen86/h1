#!/bin/sh
# usage: spawn.sh SESSION-NAME BRIEF-FILE   -> one interactive Pi/muse helper, hosted by h1, silently on workspace 4
set -e
H1=/home/shin/Projects/h1/target/debug/h1
# Briefs are looked up next to this script unless BRIEFS or an absolute path is given.
HERE=$(cd "$(dirname "$0")" && pwd)
BRIEFS=${BRIEFS:-$HERE}
case "$2" in /*) BRIEF=$2;; *) BRIEF=$BRIEFS/$2;; esac
CMD="$H1 open -n $1 --cwd /home/shin/Projects/h1 --terminal ghostty --role worker --model muse/muse --timeout 60 -- pi --provider muse --model muse --no-session @$BRIEF 'Do the task described in the attached brief. Work on your own until it is finished, then print the final report it asks for.'"
hyprctl dispatch "hl.dsp.exec_cmd(\"$CMD\", { workspace = \"4 silent\" })"
