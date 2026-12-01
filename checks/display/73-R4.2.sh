#!/bin/bash
# requirement: R4.2
# needs: A
# threshold: the window's resizes (logged `gpu: display WxH`) reach niri's output: its mode is the last size, within 1 s of the log line
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

niri() { guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg outputs" 2>/dev/null || true; }
sizes=$(sed -n 's/^gpu: display 0 \([0-9]*x[0-9]*\),.*/\1/p' "$RUN/hypervisor.log" | paste -sd ' ' -)
last=${sizes##* }
seen=$(niri | sed -n 's/^ *Current mode: \([0-9]*x[0-9]*\).*/\1/p' | head -1)
measured "window sizes ${sizes:-none}; niri ${seen:-no output}"
[ -n "$last" ] && [ "$seen" = "$last" ]
