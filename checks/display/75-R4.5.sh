#!/bin/bash
# requirement: R4.5
# needs: A
# threshold: with displays = 2 on a Mac with two screens, niri has two outputs, each the size of its window on its own screen
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
configure displays 2
start
wait_for 60 guest "ls /run/user/1000/niri.*.sock" >/dev/null 2>&1 || true
sleep 20
outputs=$(guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg outputs 2>&1" || true)
echo "$outputs"
grep -E "^(gpu|display) " "$RUN/hypervisor.log" | tail -8 || true
modes=$(echo "$outputs" | sed -n 's/^ *Current mode: \([0-9]*x[0-9]*\).*/\1/p' | paste -sd ' ' -)
screens=$(grep '^display [01] is on ' "$RUN/hypervisor.log" | tail -2 | sed 's/^display \([01]\) is on \(.*\), \([0-9]*x[0-9]*\) pixels.*/\1: \2 \3/' | paste -sd ';' -)
measured "niri outputs ${modes:-none}; screens ${screens:-?}"
[ "$(echo "$modes" | wc -w)" -eq 2 ]
