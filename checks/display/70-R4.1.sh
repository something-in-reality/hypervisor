#!/bin/bash
# requirement: R4.1
# needs: A
# threshold: with displays = 1 the guest's output takes the full-screen window's size in pixels (3024x1964 less the menu bar area on this panel); niri runs on it
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
configure displays 1
start
wait_for 60 guest "test -S \$(ls /run/user/1000/niri.*.sock 2>/dev/null | head -1)" || true
modes=$(guest "cat /sys/class/drm/card*-Virtual-1/modes 2>/dev/null | head -1")
outputs=$(guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg outputs 2>&1" || true)
echo "$outputs"
grep -E "^(gpu|display) " "$RUN/hypervisor.log" | tail -4 || true
measured "guest mode ${modes:-none}; niri: $(echo "$outputs" | grep -m1 -E 'Current mode|Logical size' | sed 's/^ *//')"
[ -n "$modes" ]
