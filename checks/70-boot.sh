#!/bin/bash
# requirement: measure: start and stop
# needs: A
# threshold: none: reports run to first ssh from saved state and cold, stop with save and the save size
# checkpoint: M
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stopping=$(elapsed stop)
save=$(($(stat -f %z "$DIR/machine.vzsave") >> 20))
restore=$(elapsed start)
stop
touch "$DIR/disk.raw"
before=$(($(wc -l <"$RUN/hypervisor.log")))
cold=$(elapsed start)
analyze=$(guest "systemctl is-system-running --wait >/dev/null; systemd-analyze" | sed -n 1p)
agent=$(tail -n +$((before + 1)) "$RUN/hypervisor.log" | sed -n 's/^the agent answered \(.*\) s after the start$/\1/p' | sed -n 1p)
guest "systemd-analyze critical-chain hypervisor-ssh.socket; systemd-analyze blame | sed -n 1,15p"
guest "journalctl -b -o short-monotonic | sed -n '1,/Switching root/p' | grep -E 'Start|Finish|Reach|Switching' | tail -40"
measured "cold $cold s (agent $agent s; $analyze), restore $restore s, stop with save $stopping s, save $save MiB"
