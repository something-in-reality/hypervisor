#!/bin/bash
# requirement: R8.4
# needs: A
# threshold: with a hardware change pending, SIGTERM ends the hypervisor within 55 s (launchd's SIGKILL comes at 60), the previous boot's journal ends with "Reached target System Power Off", the next boot's fsck finds the root clean, and nothing is forced; SIGTERM 1 s after a start ends it within 55 s, powered off or with "FORCED STOP" logged
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'restart_default' EXIT

configure sound '{ output = true }'
sleep 3
seconds=$(elapsed stop) || seconds="failed $seconds"
start
clean=$(shutdown_evidence)
forced=$(grep -c 'FORCED STOP' "$RUN/hypervisor.log" || true)
echo "stop with a hardware change: $seconds s; $clean; forced stops logged $forced"

# A stop early in the boot, with a hardware change pending, so its state is not saved: the guest
# powers off (the firmware acts on the power button) or is stopped by force, within the deadline.
stop
configure sound '{ output = true }'
rm -f "$RUN/pid" "$RUN/status"
HOME=$HV_HOME /bin/sh -c '"$0" run "$1" & echo $! >"$2/pid"; wait $!; echo $? >"$2/status"' \
  "$HV" "$CFG" "$RUN" </dev/null >>"$RUN/hypervisor.log" 2>&1 &
wait_for 5 test -s "$RUN/pid"
sleep 1
began=$(milliseconds)
stop || true
early=$(calc "($(milliseconds) - $began) / 1000")
loud=$(grep -c 'FORCED STOP' "$RUN/hypervisor.log" || true)
grep 'FORCED STOP' "$RUN/hypervisor.log" | tail -n 1 || true
write_config
start

measured "stop $seconds s, $clean, forced $forced; early stop $early s, forced $((loud - forced))"
[ "$(calc "$seconds <= 55")" = 1 ] && [ "$clean" = "poweroff yes fsck clean" ] && [ "$forced" = 0 ] &&
  [ "$(calc "$early <= 55")" = 1 ]
