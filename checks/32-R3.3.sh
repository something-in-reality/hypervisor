#!/bin/bash
# requirement: R3.3
# needs: A
# threshold: with 8 GiB on the Mac: guests of 4 and 3 GiB; the second reduced to 2 GiB (plan line, balloon about 1 GiB), within 5 s of the first stopping its plan shows no memory change, and at pressure level 1 its balloon is near 0
# checkpoint: C3
# shellcheck source=lib.sh disable=SC2030,SC2031 # second() sets the second guest's variables in a subshell
. "$(dirname "$0")/lib.sh"

# Runs `command…` for the second guest, in RUN/second.
second() (
  RUN=$RUN/second
  DIR=$RUN
  CFG=$RUN/scratch.toml
  NAME=scratch-second
  GUEST="ssh -F $RUN/ssh_config scratch"
  "$@"
)
released() {
  [ "$(second balloon)" -le 100 ]
}
# Whether the second's limit is back at 3 GiB: plan of its own file prints no memory line.
unreduced() {
  local out
  out=$("$HV" plan "$RUN/second/scratch.toml" 2>/dev/null) && ! echo "$out" | grep -q '^memory '
}
trap 'second stop || true; rm -rf "$RUN/second"; write_config' EXIT

export HYPERVISOR_TEST_HOST_MEMORY=8589934592
stop
configure memory '"4GiB"'
start
second create
second configure memory '"3GiB"'
second configure home false
second start
plan=$("$HV" plan "$RUN/second/scratch.toml" || true)
printf '%s\n' "$plan"
reduced=$(second balloon)
stop
seconds=$(elapsed wait_for 5 unreduced) || seconds=none
level=$(pressure)
emptied=$(elapsed wait_for 5 released) || emptied=none
if [ "$level" -eq 1 ]; then
  held="balloon released after $emptied s"
else
  held="balloon $(second balloon) MiB held at pressure level $level"
fi
measured "plan: $plan; second guest balloon $reduced MiB; limit back at 3 GiB $seconds s after the first stopped; $held"

second stop
write_config
unset HYPERVISOR_TEST_HOST_MEMORY
start
[ "$plan" = "memory 3GiB -> 2GiB reduced: $NAME holds 4GiB" ] &&
  [ "$reduced" -ge 900 ] && [ "$seconds" != none ] &&
  { [ "$level" -ne 1 ] || [ "$emptied" != none ]; }
