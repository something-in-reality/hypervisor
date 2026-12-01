#!/bin/bash
# requirement: measure: idle CPU
# needs: A
# threshold: none: reports the CPU of the hypervisor and of its VM process over 60 s with the guest idle and its home unmounted
# checkpoint: M
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# Prints the CPU seconds process `pid` has used, from ps's `M:SS.hh` or `H:MM:SS.hh`.
cpu() {
  ps -o cputime= -p "$1" | awk -F: '{ s = 0; for (i = 1; i <= NF; i++) s = s * 60 + $i; print s }'
}
# The home unmounted, so nothing on the Mac reading it counts.
trap write_config EXIT
configure home false
hypervisor=$(cat "$RUN/pid")
vm=$(vm_process)
sleep 10
h0=$(cpu "$hypervisor")
v0=$(cpu "$vm")
sleep 60
h1=$(cpu "$hypervisor")
v1=$(cpu "$vm")
guest "top -b -n 1 -w 160 | sed -n 1,12p" || true
measured "load $(guest "cut -d' ' -f1-3 /proc/loadavg"); hypervisor $(calc "($h1 - $h0) / 60 * 100")% of a core, VM process $(calc "($v1 - $v0) / 60 * 100")% of a core"
