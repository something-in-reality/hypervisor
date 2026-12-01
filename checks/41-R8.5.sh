#!/bin/bash
# requirement: R8.5
# needs: A
# threshold: the save is gone after a restore; a touched disk boots; clock within 2 s of the Mac within 5 s of a restore that followed a 20 s stop
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# Prints the guest clock's distance from the Mac's in seconds.
offset() {
  local d
  d=$(($(guest date +%s) - $(date +%s)))
  echo "${d#-}"
}
synced() {
  [ "$(offset)" -le 2 ]
}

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
first=$(offset)
seconds=$(elapsed wait_for 5 synced) || seconds=none
measured "save removed after restore $removed; touched disk booted $booted; restored $restored with the clock $first s off, within 2 s after $seconds s"
[ "$removed" = yes ] && [ "$booted" = yes ] && [ "$restored" = yes ] && [ "$seconds" != none ]
