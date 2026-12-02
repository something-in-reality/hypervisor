#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: GL on the GPU, as niri and its clients find it with no override: the guest's renderer is virgl, the Mac's is ANGLE's Metal backend, and glmark2 under niri on it scores above llvmpipe's in the same run
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

sleep 10
info=$(guest "eglinfo -B -p gbm 2>&1")
renderer=$(echo "$info" | sed -n 's/^OpenGL ES profile renderer: //p' | head -1)
host=$(sed -n "s/.*renderer='\([^']*\)'.*/\1/p" "$RUN/hypervisor.log" | head -1)
# glmark2 under niri, on the GPU and then on llvmpipe, measured the same way.
glmark() {
  guest "cd /tmp && XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=\$(basename \$(ls /run/user/1000/niri.*.sock | head -1) | cut -d. -f2) timeout 90 runuser -u scratch -- env $1 glmark2-es2-wayland --off-screen -s 1920x1080 -b build:duration=5 -b texture:duration=5 -b shading:duration=5 2>&1" || true
}
mark=$(glmark "")
soft=$(glmark LIBGL_ALWAYS_SOFTWARE=1)
echo "$mark"
echo "$soft"
client=$(echo "$mark" | sed -n 's/^ *GL_RENDERER: *//p' | head -1)
score=$(echo "$mark" | sed -n 's/^ *glmark2 Score: //p' | head -1)
llvmpipe=$(echo "$soft" | sed -n 's/^ *glmark2 Score: //p' | head -1)
measured "guest ${renderer:-no renderer} on ${host:-no host renderer}; glmark2 1920x1080 offscreen: ${client:-?} ${score:-none}, llvmpipe ${llvmpipe:-none}"
case "$renderer $host $client" in *virgl*Metal*virgl*) ;; *) exit 1 ;; esac
[ -n "$score" ] && [ -n "$llvmpipe" ] && [ "$score" -gt "$llvmpipe" ]
