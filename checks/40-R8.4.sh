#!/bin/bash
# requirement: R8.4
# needs: A
# threshold: stop saves and start restores (same boot ID); with sound changed, stop saves nothing and start boots
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'write_config' EXIT

id=$(boot_id)
stop
saved=no
if [ -e "$DIR/machine.vzsave" ]; then saved=yes; fi
start
same=no
if [ "$(boot_id)" = "$id" ]; then same=yes; fi

id=$(boot_id)
configure sound '{ output = true }'
sleep 3
stop
changed_saved=no
if [ -e "$DIR/machine.vzsave" ]; then changed_saved=yes; fi
start
booted=no
if [ "$(boot_id)" != "$id" ]; then booted=yes; fi

write_config
stop
start
measured "saved $saved, same boot ID $same; with sound changed: saved $changed_saved, new boot ID $booted"
[ "$saved" = yes ] && [ "$same" = yes ] && [ "$changed_saved" = no ] && [ "$booted" = yes ]
