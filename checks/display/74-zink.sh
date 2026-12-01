#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: GL in the guest (what Firefox's WebRender uses) runs on zink over Venus on the Apple GPU: eglinfo's renderer names zink and Venus
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

info=$(guest "MESA_LOADER_DRIVER_OVERRIDE=zink eglinfo -B -p surfaceless 2>&1")
echo "$info"
renderer=$(echo "$info" | sed -n 's/^OpenGL core profile renderer: //p' | head -1)
measured "${renderer:-no renderer}"
case "$renderer" in *zink*Venus*) ;; *) exit 1 ;; esac
