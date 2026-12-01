#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: vkmark's cube scene, rendered offscreen at the scanout's size through Venus, at 114 frames per second or more; lavapipe (software) for comparison
# checkpoint: C2
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

size=${HYPERVISOR_GPU:-1920x1080}
venus=$(guest "vkmark --winsys headless -s $size -b cube:duration=10 -b shading:shading=phong:duration=10 2>&1")
echo "$venus"
lavapipe=$(guest "VK_DRIVER_FILES=\$(ls /run/opengl-driver/share/vulkan/icd.d/lvp_icd.*.json) vkmark --winsys headless -s $size -b cube:duration=10 2>&1")
echo "$lavapipe"
fps() { sed -n "s/^\[$1\].* FPS: \([0-9]*\).*/\1/p" | head -1; }
cube=$(echo "$venus" | fps cube)
phong=$(echo "$venus" | fps shading)
soft=$(echo "$lavapipe" | fps cube)
measured "$size: Venus cube ${cube:-none} fps, phong ${phong:-none} fps; lavapipe cube ${soft:-none} fps"
[ -n "$cube" ] && [ "$cube" -ge 114 ]
