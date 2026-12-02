#!/bin/bash
# requirement: R9.3
# needs: A
# threshold: the guest sends no discards: discard_max_bytes of /dev/vda is 0, fstrim fails as not supported, fstrim.timer is not active, and du -k of disk.raw does not fall after a 1 GiB file is deleted
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'guest rm -f /root/discard || true' EXIT

usage() { du -k "$DIR/disk.raw" | cut -f1; }
limit=$(guest 'cat /sys/block/vda/queue/discard_max_bytes')
timer=$(guest 'systemctl is-active fstrim.timer' || true)
guest 'dd if=/dev/urandom of=/root/discard bs=1M count=1024 conv=fsync status=none'
written=$(usage)
guest 'rm /root/discard && sync'
trim=$(guest 'fstrim -v / 2>&1' || true)
sleep 5
after=$(usage)
measured "discard_max_bytes $limit; fstrim.timer $timer; fstrim: '$trim'; du -k after writing $written, after deleting and fstrim $after"
[ "$limit" = 0 ] && [ "$timer" != active ] && echo "$trim" | grep -qi 'not supported' &&
  [ "$after" -ge $((written - 64 * 1024)) ]
