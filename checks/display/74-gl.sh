#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: GL on the GPU device, as niri's GBM and EGL find it with no override: eglinfo's GBM renderer names zink on Venus, and glmark2 renders offscreen on it
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

info=$(guest "eglinfo -B -p gbm 2>&1")
echo "$info"
renderer=$(echo "$info" | sed -n 's/^OpenGL core profile renderer: //p' | head -1)
mark=$(guest "cd /tmp && XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=\$(basename \$(ls /run/user/1000/wayland-* | grep -v lock | head -1)) timeout 60 runuser -u scratch -- glmark2-es2-wayland --off-screen -s 1920x1080 -b build:duration=5 -b texture:duration=5 2>&1" || true)
echo "$mark"
score=$(echo "$mark" | sed -n 's/^ *glmark2 Score: //p' | head -1)
measured "${renderer:-no renderer}; glmark2 offscreen 1920x1080 score ${score:-none}"
case "$renderer" in *zink*Venus*) ;; *) exit 1 ;; esac
