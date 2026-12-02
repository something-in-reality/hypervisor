#!/bin/bash
# requirement: R1.9
# needs: A
# threshold: with a directory block of the root zeroed and the power cut, the next boot repairs the root in the initrd (fsck.repair=yes) and reaches ssh within 120 s, where preen would stop at "UNEXPECTED INCONSISTENCY"
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'restart_default' EXIT

# A directory whose first block is zeroed under the file system, then a power cut before the
# kernel writes anything over it. A clean reboot first, so the journal no longer holds the directory and its replay cannot restore it.
guest 'mkdir -p /root/victim && for i in $(seq 50); do echo $i >/root/victim/f$i; done'
id=$(boot_id)
guest 'systemctl reboot' || true
rebooted() { local now; now=$(boot_id 2>/dev/null) && [ -n "$now" ] && [ "$now" != "$id" ]; }
wait_for 120 rebooted
block=$(guest 'debugfs -R "blocks /root/victim" /dev/disk/by-partlabel/root 2>/dev/null | cut -d " " -f 1')
guest "echo 3 >/proc/sys/vm/drop_caches; dd if=/dev/zero of=/dev/disk/by-partlabel/root bs=4096 seek=$block count=1 conv=notrunc oflag=direct status=none"
# The kernel meets the damage and records it in the superblock, which makes the next boot's fsck
# check the whole file system, as on a guest that ran into damage.
guest 'ls /root/victim >/dev/null 2>&1; sync; sleep 6; dumpe2fs -h /dev/disk/by-partlabel/root 2>/dev/null | grep -i "state"'
kill -9 "$(cat "$RUN/pid")"
wait_for 10 test -s "$RUN/status"
booted=yes
start || booted=no
fsck=$(guest "journalctl -b 0 -o cat -t systemd-fsck | grep '^root: '" || true)
printf '%s\n' "$fsck"
repaired=$(echo "$fsck" | grep -c -i -E 'salvag|fixed|was modified|corrupted' || true)
guest 'rm -rf /root/victim /lost+found/*' || true
measured "directory block $block zeroed; booted $booted; fsck lines naming a repair $repaired"
[ "$booted" = yes ] && [ "$repaired" -ge 1 ]
