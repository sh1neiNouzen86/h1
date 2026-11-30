#!/bin/bash
# keepalive.sh NAME...   Supervisor loop for interactive helper sessions (a hand-written `h1 guard`).
#   every POLL seconds: read each session's state and screen
#   - session gone                      -> report once
#   - state asking                      -> report with the screen tail (a human or the lead answers; never auto-answered)
#   - todo list fully checked off       -> report FINISHED once, never nudge again
#   - stalled for STALL_POLLS polls in a row, todos still open -> send one nudge (cap MAX_NUDGES per session)
# Plain loop, explicit counters, no recursion. DRY=1 prints instead of sending. ONCE=1 does one pass.
H1=/home/shin/Projects/h1/target/debug/h1
POLL=${POLL:-20}; STALL_POLLS=${STALL_POLLS:-3}; MAX_NUDGES=${MAX_NUDGES:-6}
NUDGE='Keep going: take the next unfinished todo and make the next edit now. No summaries, no re-reading files you already read. If every todo is done and your final report is printed, say only: done.'
declare -A stalled nudges fin gone asked known
# No arguments = discover every session named muse-* on each pass (new helpers are picked up automatically).
while true; do
  if [ $# -gt 0 ]; then for a in "$@"; do known[$a]=1; done; else
    for a in $($H1 list 2>/dev/null | awk '$1 ~ /^muse-/ {print $1}'); do known[$a]=1; done; fi
  for name in "${!known[@]}"; do
    [ -n "${fin[$name]}" ] || [ -n "${gone[$name]}" ] && continue
    state=$($H1 list 2>/dev/null | awk -v n="$name" '$1==n {print $2}')
    if [ -z "$state" ]; then gone[$name]=1; echo "[$name] session is gone"; continue; fi
    screen=$($H1 screen -n "$name" 2>/dev/null)
    pending=$(printf '%s\n' "$screen" | grep -cE '^\s*(○|▶) ')
    ticked=$(printf '%s\n' "$screen" | grep -cE '^\s*✓ ')
    if [ "$pending" -eq 0 ] && [ "$ticked" -gt 0 ]; then
      fin[$name]=1; echo "[$name] FINISHED: todo list fully checked off ($ticked done)"; continue
    fi
    # A helper without a todo list that answers a nudge with a bare "done" line is finished too.
    if printf '%s\n' "$screen" | grep -qE '^\s*done\.?\s*$'; then
      fin[$name]=1; echo "[$name] FINISHED: answered done"; continue
    fi
    if [ "$state" = asking ]; then
      if [ -z "${asked[$name]}" ]; then asked[$name]=1; echo "[$name] ASKING, needs the lead:"; printf '%s\n' "$screen" | grep -v '^\s*$' | tail -8 | sed "s/^/[$name]   /"; fi
      continue
    fi
    asked[$name]=""
    if [ "$state" = stalled ]; then stalled[$name]=$(( ${stalled[$name]:-0} + 1 )); else stalled[$name]=0; fi
    if [ "${stalled[$name]}" -ge "$STALL_POLLS" ]; then
      if [ "${nudges[$name]:-0}" -ge "$MAX_NUDGES" ]; then
        echo "[$name] stalled and out of nudges (${MAX_NUDGES}); needs the lead"; fin[$name]=1; continue
      fi
      nudges[$name]=$(( ${nudges[$name]:-0} + 1 )); stalled[$name]=0
      if [ -n "$DRY" ]; then echo "[$name] would nudge ${nudges[$name]}/$MAX_NUDGES (pending=$pending)"; else
        $H1 send -n "$name" --paced -e "$NUDGE" >/dev/null 2>&1
        echo "[$name] nudged ${nudges[$name]}/$MAX_NUDGES (todos open: $pending)"; fi
    fi
  done
  [ -n "$ONCE" ] && break
  sleep "$POLL"
done
