#!/bin/bash
# requirement: R4.3
# needs: A
# threshold: during continuous animation (vkcube under niri, through Venus), presented frames per second at least 114, from the window's drawables' presentedTime
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg action spawn -- vkcube --wsi wayland" || true
sleep 12
if [ -n "${HYPERVISOR_GPU_CAPTURE:-}" ]; then touch "$HYPERVISOR_GPU_CAPTURE/capture"; fi
sleep 6
presented=$(grep "^display 0: " "$RUN/hypervisor.log" | tail -1 || true)
device=$(grep "^gpu: " "$RUN/hypervisor.log" | tail -1 || true)
echo "$presented"; echo "$device"
guest "journalctl -b --no-pager -t niri | tail -15" || true
measured "${presented:-no presented frames}; ${device:-}"
rate=$(echo "$presented" | sed -n 's/.*(\([0-9]*\)\.[0-9]*\/s).*/\1/p')
[ -n "$rate" ] && [ "$rate" -ge 114 ]
