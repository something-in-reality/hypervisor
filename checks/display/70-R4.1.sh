#!/bin/bash
# requirement: R4.1
# needs: A
# threshold: with displays = 1 the window covers its screen and niri's output takes its size in pixels, at the scale the panel's density gives (2 on a Retina screen)
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
configure displays 1
start
wait_for 60 guest "ls /run/user/1000/niri.*.sock" >/dev/null 2>&1 || true
sleep 5
outputs=$(guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg outputs 2>&1" || true)
echo "$outputs"
grep -E "^(gpu|display) " "$RUN/hypervisor.log" | tail -6 || true
# The window covers its screen; a later resize is logged as `gpu: display 0 WxH`.
window=$( (sed -n 's/^display 0 is on .*, \([0-9]*x[0-9]*\) pixels.*/\1/p' "$RUN/hypervisor.log"
  sed -n 's/^gpu: display 0 \([0-9]*x[0-9]*\),.*/\1/p' "$RUN/hypervisor.log") | tail -1)
mode=$(echo "$outputs" | sed -n 's/^ *Current mode: \([0-9]*x[0-9]*\).*/\1/p' | head -1)
scale=$(echo "$outputs" | sed -n 's/^ *Scale: \([0-9.]*\).*/\1/p' | head -1)
measured "window ${window:-?}; niri ${mode:-no output} at scale ${scale:-?}"
[ -n "$mode" ] && [ "$mode" = "$window" ] && [ "${scale%%.*}" -ge 2 ]
