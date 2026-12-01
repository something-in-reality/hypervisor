#!/bin/bash
# requirement: R3.3
# needs: A
# threshold: with 8 GiB on the Mac: guests of 4 and 3 GiB; the second reduced to 2 GiB (plan line, balloon about 1 GiB), its balloon near 0 within 5 s of the first stopping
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
seconds=$(elapsed wait_for 5 released) || seconds=none
after=$(second balloon)
measured "plan: $plan; second guest balloon $reduced MiB, then $after MiB $seconds s after the first stopped"

second stop
write_config
unset HYPERVISOR_TEST_HOST_MEMORY
start
[ "$plan" = "memory 3GiB -> 2GiB reduced: $NAME holds 4GiB" ] &&
  [ "$reduced" -ge 900 ] && [ "$seconds" != none ]
