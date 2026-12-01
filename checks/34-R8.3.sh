#!/bin/bash
# requirement: R8.3
# needs: A
# threshold: memory 3 -> 2 GiB in the file: balloon 900 MiB or more within 5 s, same boot ID, a tmux session survives; back to 3 GiB: balloon 100 MiB or less within 5 s
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

inflated() {
  [ "$(balloon)" -ge 900 ]
}
deflated() {
  [ "$(balloon)" -le 100 ]
}
trap restart_default EXIT
stop
configure memory '"3GiB"'
start

id=$(boot_id)
guest tmux new-session -d -s r83 sleep infinity
configure memory '"2GiB"'
lowered=$(elapsed wait_for 5 inflated) || lowered=none
size=$(balloon)
same=no
if [ "$(boot_id)" = "$id" ]; then same=yes; fi
session=no
if guest tmux has-session -t r83; then session=yes; fi
guest tmux kill-session -t r83 || true
configure memory '"3GiB"'
raised=$(elapsed wait_for 5 deflated) || raised=none
measured "balloon $size MiB after $lowered s; same boot ID $same; tmux session $session; balloon released after $raised s"
[ "$lowered" != none ] && [ "$same" = yes ] && [ "$session" = yes ] && [ "$raised" != none ]
