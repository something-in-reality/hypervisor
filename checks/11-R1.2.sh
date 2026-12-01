#!/bin/bash
# requirement: R1.2
# needs: A
# threshold: a session printing date every second survives systemctl restart belmont
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

out=$RUN/R1.2.out
# shellcheck disable=SC2086 # GUEST is an ssh command line
$GUEST 'while sleep 1; do date; done' </dev/null >"$out" 2>&1 &
session=$!
sleep 3
guest systemctl restart belmont
sleep 3
before=$(($(wc -l <"$out")))
sleep 3
after=$(($(wc -l <"$out")))
alive=no
kill -0 "$session" 2>/dev/null && alive=yes
kill "$session" 2>/dev/null || true
measured "session alive $alive, $before -> $after lines after the restart"
[ "$alive" = yes ] && [ "$after" -gt "$before" ]
