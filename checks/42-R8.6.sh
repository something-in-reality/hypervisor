#!/bin/bash
# requirement: R8.6
# needs: A
# threshold: stop and start of the same binary within 15 s: same boot ID, a sleep infinity alive
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

restart() {
  stop && start
}

id=$(boot_id)
guest systemd-run --unit=r86 sleep infinity
seconds=$(elapsed restart)
same=no
if [ "$(boot_id)" = "$id" ]; then same=yes; fi
alive=no
if guest systemctl is-active --quiet r86; then alive=yes; fi
guest systemctl stop r86 || true
measured "restart in $seconds s; same boot ID $same; sleep alive $alive"
[ "$same" = yes ] && [ "$alive" = yes ] && [ "$(calc "$seconds <= 15")" = 1 ]
