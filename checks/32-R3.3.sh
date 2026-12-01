#!/bin/bash
# requirement: R3.3
# needs: A
# threshold: with 8 GiB on the Mac: 4 GiB and 3 GiB guests; the second at 2 GiB, plan says reduced, 3 GiB within 5 s of the first stopping
# checkpoint: C3
# shellcheck source=lib.sh disable=SC2030,SC2031 # second() sets the second guest's variables in a subshell
. "$(dirname "$0")/lib.sh"

# Runs `command…` for the second guest, in RUN/second.
second() (
  RUN=$RUN/second
  DIR=$RUN
  CFG=$RUN/scratch.toml
  NAME=$NAME-2
  GUEST="ssh -F $RUN/ssh_config scratch"
  "$@"
)
grown() {
  [ "$(second memory_total)" -gt 2684354560 ]
}
trap 'second stop || true; rm -rf "$RUN/second"; write_config' EXIT

export HYPERVISOR_TEST_HOST_MEMORY=8589934592
stop
configure memory '"4GiB"'
start
second create
second configure memory '"3GiB"'
second start
plan=$("$HV" plan "$RUN/second/scratch.toml" || true)
printf '%s\n' "$plan"
reduced=$(second memory_total)
stop
seconds=$(elapsed wait_for 5 grown) || seconds=none
grew=$(second memory_total)
measured "plan: $plan; second guest $reduced bytes, then $grew bytes $seconds s after the first stopped"

second stop
write_config
unset HYPERVISOR_TEST_HOST_MEMORY
start
[ "$plan" = "memory 3GiB -> 2GiB reduced: $NAME holds 4GiB" ] &&
  [ "$reduced" -le 2147483648 ] && [ "$seconds" != none ]
