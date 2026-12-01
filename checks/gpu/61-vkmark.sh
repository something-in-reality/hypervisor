#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: vkmark scenes rendered offscreen at the scanout's size through Venus, the slowest at 114 frames per second or more; the same scenes on lavapipe (software) for comparison
# checkpoint: C2
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

size=${HYPERVISOR_GPU:-1920x1080}
scenes="-b cube -b shading:shading=phong -b texture -b effect2d:kernel=edge"
venus=$(guest "vkmark --winsys headless -s $size $scenes 2>&1")
echo "$venus"
lavapipe=$(guest "VK_DRIVER_FILES=\$(ls /run/opengl-driver/share/vulkan/icd.d/lvp_icd.*.json) vkmark --winsys headless -s $size $scenes 2>&1")
echo "$lavapipe"
# Prints `scene=fps` for each scene, space-separated.
fps() { sed -n 's/^\[\([a-z0-9]*\)\].* FPS: \([0-9]*\).*/\1=\2/p' | paste -sd ' ' -; }
measured "$size Venus: $(echo "$venus" | fps); lavapipe: $(echo "$lavapipe" | fps)"
slowest=$(echo "$venus" | sed -n 's/.* FPS: \([0-9]*\).*/\1/p' | sort -n | head -1)
[ -n "$slowest" ] && [ "$slowest" -ge 114 ]
