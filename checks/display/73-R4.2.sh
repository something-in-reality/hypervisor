#!/bin/bash
# requirement: R4.2
# needs: A
# threshold: the window's resize into full screen (logged `gpu: display WxH`) reaches niri's output within 1 s
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

size=$(sed -n "s/^gpu: display \([0-9]*x[0-9]*\),.*/\1/p" "$RUN/hypervisor.log" | tail -1)
niri() { guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg outputs" 2>/dev/null; }
seen=$(niri | grep -o 'Current mode: [0-9]*x[0-9]*' | head -1 || true)
measured "window ${size:-not resized}; niri ${seen:-no output}"
[ -n "$size" ] && [ "${seen#Current mode: }" = "$size" ]
