#!/bin/bash
# requirement: C9 disk modes
# needs: A
# threshold: reports, under caching automatic and synchronization full, the guest's sequential write and 4k writes with fsync each (fio, direct I/O) beside the Mac's 4k writes with F_FULLFSYNC each
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'guest rm -f /root/fio || true; rm -f "$RUN/fullfsync"' EXIT

fio() {
  guest "fio --name=c9 --filename=/root/fio --size=256M --direct=1 --ioengine=psync $*" |
    sed -n 's/^ *write: IOPS=\([^,]*\), BW=\([^ ]*\).*/\1 IOPS, \2/p'
}
sequential=$(fio --rw=write --bs=1M)
synced=$(fio --rw=write --bs=4k --fsync=1 --runtime=10 --time_based)

# The Mac's own rate: 4 KiB writes, each followed by F_FULLFSYNC (fcntl 51), for 5 s.
mac=$(perl -e '
  open(my $f, ">", $ARGV[0]) or die "$!";
  my ($n, $end, $block) = (0, time + 5, "x" x 4096);
  while (time < $end) { syswrite($f, $block) or die "$!"; fcntl($f, 51, 0) or die "$!"; $n++ }
  printf "%d", $n / 5;
' "$RUN/fullfsync")

measured "guest sequential write $sequential; guest 4k write+fsync $synced; Mac 4k write+F_FULLFSYNC $mac/s"
[ -n "$sequential" ] && [ -n "$synced" ] && [ -n "$mac" ]
