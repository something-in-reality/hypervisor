#!/bin/bash
# requirement: R3.2
# needs: A
# threshold: 700 MiB or more of the VM process returns within 60 s of stress-ng --vm-bytes 1G; pressure level 1
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

vm=$(vm_process)
before=$(resident "$vm")
# shellcheck disable=SC2086 # GUEST is an ssh command line
$GUEST stress-ng --vm 1 --vm-bytes 1G -t 20s </dev/null >/dev/null 2>&1 &
stress=$!
peak=$before
while kill -0 "$stress" 2>/dev/null; do
  now=$(resident "$vm")
  [ "$now" -le "$peak" ] || peak=$now
  sleep 1
done
wait "$stress"
sleep 60
after=$(resident "$vm")
level=$(sysctl -n kern.memorystatus_vm_pressure_level)
measured "VM process $vm resident: before $before MiB, peak $peak MiB, 60 s after $after MiB; $((peak - after)) MiB returned; pressure level $level"
[ $((peak - after)) -ge 700 ] && [ "$level" -eq 1 ]
