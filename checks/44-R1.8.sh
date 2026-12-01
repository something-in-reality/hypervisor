#!/bin/bash
# requirement: R1.8
# needs: A
# threshold: after a panic, a new boot ID within 60 s and systemctl is-system-running answers running
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

rebooted() {
  local now
  now=$(boot_id 2>/dev/null) && [ -n "$now" ] && [ "$now" != "$id" ]
}

id=$(boot_id)
# shellcheck disable=SC2086 # GUEST is an ssh command line
$GUEST 'echo c >/proc/sysrq-trigger' </dev/null >/dev/null 2>&1 &
panic=$!
seconds=$(elapsed wait_for 60 rebooted) || seconds=none
kill "$panic" 2>/dev/null || true
state=$(guest systemctl is-system-running --wait || true)
measured "new boot ID after $seconds s; $state"
[ "$seconds" != none ] && [ "$state" = running ]
