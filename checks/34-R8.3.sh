#!/bin/bash
# requirement: R8.3
# needs: A
# threshold: memory 3 -> 2 GiB in the file: balloon 900 MiB or more within 5 s, same boot ID, a tmux session survives; back to 3 GiB: within 5 s plan shows the limit at 3 GiB, and at pressure level 1 the balloon is 100 MiB or less
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

inflated() {
  [ "$(balloon)" -ge 900 ]
}
deflated() {
  [ "$(balloon)" -le 100 ]
}
# Whether the running limit is 3 GiB: plan of a 2 GiB candidate starts `memory 3GiB -> 2GiB`.
limit_raised() {
  "$HV" plan "$candidate" 2>/dev/null | grep -q '^memory 3GiB -> 2GiB'
}
trap restart_default EXIT
stop
configure memory '"3GiB"'
start
candidate=$RUN/candidate.toml
cp "$CFG" "$candidate"
CFG=$candidate configure memory '"2GiB"'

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
raised=$(elapsed wait_for 5 limit_raised) || raised=none
level=$(pressure)
released=$(elapsed wait_for 5 deflated) || released=none
if [ "$level" -eq 1 ]; then
  held="balloon released after $released s"
else
  held="balloon $(balloon) MiB held at pressure level $level"
fi
measured "balloon $size MiB after $lowered s; same boot ID $same; tmux session $session; limit 3 GiB after $raised s; $held"
[ "$lowered" != none ] && [ "$same" = yes ] && [ "$session" = yes ] && [ "$raised" != none ] &&
  { [ "$level" -ne 1 ] || [ "$released" != none ]; }
