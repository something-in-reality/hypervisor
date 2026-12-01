#!/bin/bash
# requirement: R1.9
# needs: A
# threshold: after kill -9 of the hypervisor, start boots within 60 s; the journal shows no fsck repair beyond journal replay
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

kill -9 "$(cat "$RUN/pid")"
wait_for 10 test -s "$RUN/status"
seconds=$(elapsed start)
fsck=$(guest 'journalctl -b | grep -i fsck' || true)
printf '%s\n' "$fsck"
repairs=$(echo "$fsck" | grep -ciE 'was modified|fixed|repaired|unexpected inconsistency' || true)
measured "booted in $seconds s; $(echo "$fsck" | grep -c . || true) fsck lines, $repairs naming a repair"
[ "$(calc "$seconds <= 60")" = 1 ] && [ "$repairs" -eq 0 ]
