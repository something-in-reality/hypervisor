#!/bin/bash
# requirement: C9 discard
# needs: A
# threshold: after writing 1 GiB, deleting it and fstrim -v /, du -k of disk.raw falls by 0.9 GiB or more within 60 s
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'guest rm -f /root/discard || true' EXIT

usage() { du -k "$DIR/disk.raw" | cut -f1; }
discard=$(guest 'lsblk -dn -o DISC-GRAN,DISC-MAX /dev/vda')
before=$(usage)
guest 'dd if=/dev/urandom of=/root/discard bs=1M count=1024 conv=fsync status=none'
written=$(usage)
guest 'rm /root/discard && sync'
trim=$(guest 'fstrim -v / 2>&1' || true)
shrunk() { [ $((written - $(usage))) -ge $((900 * 1024)) ]; }
seconds=$(elapsed wait_for 60 shrunk) || seconds=none
after=$(usage)
measured "discard granularity, maximum: $discard; du -k $before, after writing $written, after deleting and '$trim' $after (shrunk within 60 s: $seconds)"
[ "$seconds" != none ]
