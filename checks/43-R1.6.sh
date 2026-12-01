#!/bin/bash
# requirement: R1.6
# needs: A
# threshold: start to first ssh at most 5 s from saved state and 10 s cold
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
saved=$(elapsed start)
stop
touch "$DIR/disk.raw"
cold=$(elapsed start)
measured "from saved state $saved s, cold $cold s"
[ "$(calc "$saved <= 5 && $cold <= 10")" = 1 ]
