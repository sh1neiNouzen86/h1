#!/bin/sh
# usage: spawn.sh SESSION-NAME BRIEF-FILE   -> one interactive Pi/muse helper, hosted by h1, silently on workspace 4
set -e
H1=/home/shin/Projects/h1/target/debug/h1
S=/tmp/claude-1000/-home-shin-Work/8ab4f5c6-8b9c-4773-8d95-b08e032851b1/scratchpad
CMD="$H1 open -n $1 --cwd /home/shin/Projects/h1 --terminal ghostty --role worker --model muse/muse --timeout 60 -- pi --provider muse --model muse --no-session @$S/$2 'Do the task described in the attached brief. Work on your own until it is finished, then print the final report it asks for.'"
hyprctl dispatch "hl.dsp.exec_cmd(\"$CMD\", { workspace = \"4 silent\" })"
