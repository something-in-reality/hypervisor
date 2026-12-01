#!/bin/bash
# requirement: R8.3
# needs: A
# threshold: memory 2 -> 3 GiB in the file: free shows it within 5 s, same boot ID, a tmux session survives
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

grown() {
  [ "$(memory_total)" -gt 2684354560 ]
}
trap 'write_config' EXIT

id=$(boot_id)
guest tmux new-session -d -s r83 sleep infinity
configure memory '"3GiB"'
seconds=$(elapsed wait_for 5 grown) || seconds=none
same=no
if [ "$(boot_id)" = "$id" ]; then same=yes; fi
session=no
if guest tmux has-session -t r83; then session=yes; fi
guest tmux kill-session -t r83 || true
measured "3 GiB after $seconds s; same boot ID $same; tmux session $session"
[ "$seconds" != none ] && [ "$same" = yes ] && [ "$session" = yes ]
