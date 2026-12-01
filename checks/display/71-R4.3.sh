#!/bin/bash
# requirement: R4.3
# needs: A
# threshold: during continuous animation (vkcube under niri, through Venus), presented frames per second, from the window's drawables' presentedTime, at least the screen's refresh rate less 5%
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg action spawn -- vkcube --wsi wayland" || true
sleep 12
if [ -n "${HYPERVISOR_GPU_CAPTURE:-}" ]; then touch "$HYPERVISOR_GPU_CAPTURE/capture"; fi
sleep 6
screen=$(grep '^display 0 is on ' "$RUN/hypervisor.log" | tail -1 || true)
presented=$(grep '^display 0: ' "$RUN/hypervisor.log" | tail -1 || true)
device=$(grep '^gpu: [0-9]* flushes' "$RUN/hypervisor.log" | tail -1 || true)
echo "$screen"; echo "$presented"; echo "$device"
guest "journalctl -b --no-pager -t niri | tail -15" || true
hz=$(echo "$screen" | sed -n 's/.* at \([0-9]*\) Hz$/\1/p')
rate=$(echo "$presented" | sed -n 's/.*(\([0-9]*\)\.[0-9]*\/s).*/\1/p')
measured "${presented:-no presented frames} on a ${hz:-?} Hz screen; ${device:-}"
[ -n "$rate" ] && [ -n "$hz" ] && [ "$(calc "$rate >= 0.95 * $hz")" = 1 ]
