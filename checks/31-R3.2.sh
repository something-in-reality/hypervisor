#!/bin/bash
# requirement: R3.2
# needs: A
# threshold: 400 MiB or more of the VM process footprint returns within 60 s of stress-ng --vm-bytes 1G --vm-keep; pressure level 1 (R3.2 7 of 10 GiB scaled to a 2 GiB guest with the controller 1 GiB headroom)
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

vm=$(vm_process)
before=$(phys_footprint "$vm")
# shellcheck disable=SC2086 # GUEST is an ssh command line
$GUEST stress-ng --vm 1 --vm-bytes 1G --vm-keep -t 20s </dev/null >/dev/null 2>&1 &
stress=$!
peak=$before
ballooned=0
end=$(($(date +%s) + 80))
while [ "$(date +%s)" -lt "$end" ]; do
  now=$(phys_footprint "$vm")
  if kill -0 "$stress" 2>/dev/null && [ "$now" -gt "$peak" ]; then peak=$now; fi
  size=$(balloon || true)
  if [ -n "$size" ] && [ "$size" -gt "$ballooned" ]; then ballooned=$size; fi
  sleep 1
done
wait "$stress"
after=$(phys_footprint "$vm")
level=$(sysctl -n kern.memorystatus_vm_pressure_level)
measured "VM process $vm footprint: before $before MiB, peak $peak MiB, 60 s after $after MiB; $((peak - after)) MiB returned; balloon peak $ballooned MiB; pressure level $level"
[ $((peak - after)) -ge 400 ] && [ "$level" -eq 1 ]
