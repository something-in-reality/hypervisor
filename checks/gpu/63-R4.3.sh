#!/bin/bash
# requirement: R4.3
# needs: A
# threshold: page flips of full-screen dumb buffers on the scanout at 114 per second or more (modetest -v), with the device's transfer time per frame; one frame captured to HYPERVISOR_GPU_CAPTURE/scanout.png
# checkpoint: C2
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

size=${HYPERVISOR_GPU:-1920x1080}
connector=$(guest "modetest -M virtio_gpu -c" | awk '/connected/ && $3 == "connected" { print $1; exit }')
flips=$(guest "timeout -s INT 12 stdbuf -oL modetest -M virtio_gpu -s $connector:$size -v 2>&1 || true" &
  sleep 6
  if [ -n "${HYPERVISOR_GPU_CAPTURE:-}" ]; then touch "$HYPERVISOR_GPU_CAPTURE/capture"; fi
  wait)
echo "$flips" | tail -20
hz=$(echo "$flips" | sed -n 's/^freq: \([0-9.]*\)Hz/\1/p' | tail -3 | paste -sd ' ' -)
device=$(grep '^gpu: ' "$RUN/hypervisor.log" | tail -1)
measured "$size: modetest ${hz:-none} Hz; ${device:-no device report}"
last=$(echo "$hz" | awk '{ print int($NF) }')
[ -n "$hz" ] && [ "$last" -ge 114 ]
