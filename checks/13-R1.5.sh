#!/bin/bash
# requirement: R1.5
# needs: A
# threshold: a guest file readable at ~/NAME within 1 s; after stop no mount and no mount point
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

home=$HOME/$NAME
guest "runuser -u scratch -- sh -c 'echo $NAME >/home/scratch/R1.5'"
seconds=$(elapsed wait_for 5 grep -sqx "$NAME" "$home/R1.5") || seconds=none
stop
mounted=no
if mount | grep -qF " on $home ("; then mounted=yes; fi
point=gone
if [ -e "$home" ]; then point=present; fi
start
measured "readable after $seconds s; after stop mounted $mounted, mount point $point"
[ "$seconds" != none ] && [ "$(calc "$seconds <= 1")" = 1 ] && [ "$mounted" = no ] && [ "$point" = gone ]
