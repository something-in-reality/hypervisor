#!/bin/bash
# requirement: R8.5
# needs: A
# threshold: the save is gone after a restore; a touched disk boots; clock within 2 s after a restore that followed a 20 s stop
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
start
removed=no
if [ ! -e "$DIR/machine.vzsave" ]; then removed=yes; fi

id=$(boot_id)
stop
touch "$DIR/disk.raw"
start
booted=no
if [ "$(boot_id)" != "$id" ]; then booted=yes; fi

id=$(boot_id)
stop
sleep 20
start
restored=no
if [ "$(boot_id)" = "$id" ]; then restored=yes; fi
offset=$(($(guest date +%s) - $(date +%s)))
offset=${offset#-}
measured "save removed after restore $removed; touched disk booted $booted; restored $restored with the clock $offset s off"
[ "$removed" = yes ] && [ "$booted" = yes ] && [ "$restored" = yes ] && [ "$offset" -le 2 ]
