#!/bin/bash
# requirement: R9.1
# needs: A
# threshold: reports fio in the guest (direct I/O, psync, queue depth 1, a 1 GiB file) for each device and mode in DISK_MODES (default: virtio-blk and NVMe, each caching, each synchronization): a new file's sequential write, then sequential write and read in 1 MiB blocks, random 4k read, 4k write with fsync each
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'guest rm -f /root/fio || true; unset HYPERVISOR_TEST_DISK; rm -f "$DIR/machine.vzsave" "$DIR/machine.json"; stop; start' EXIT

# Runs one fio job on /root/fio and prints its IOPS and bandwidth.
fio() {
  guest "fio --name=c9 --filename=/root/fio --size=1G --direct=1 --ioengine=psync $*" |
    sed -nE 's/^ *(read|write): IOPS=([^,]*), BW=([^ ]*).*/\2 IOPS, \3/p'
}

modes=${DISK_MODES:-$(for d in virtio nvme; do for c in automatic cached uncached; do
  for s in full fsync none; do echo "$d,$c,$s"; done
done; done)}
: >"$RUN/fio.txt"
for mode in $modes; do
  # Each mode boots cold: a saved state holds the device it was saved with.
  stop
  rm -f "$DIR/machine.vzsave" "$DIR/machine.json"
  export HYPERVISOR_TEST_DISK=$mode
  start
  guest rm -f /root/fio
  first=$(fio --rw=write --bs=1M)
  write=$(fio --rw=write --bs=1M)
  read=$(fio --rw=read --bs=1M)
  random=$(fio --rw=randread --bs=4k --runtime=10 --time_based)
  synced=$(fio --rw=write --bs=4k --fsync=1 --runtime=10 --time_based)
  device=$(guest 'lsblk -dn -o NAME,ROTA,SCHED,DISC-GRAN -e 7,11 | head -n 1')
  echo "$mode ($device): new file $first; write $write; read $read; random read $random; write+fsync $synced" |
    tee -a "$RUN/fio.txt"
done
measured "$(wc -l <"$RUN/fio.txt" | tr -d ' ') modes, each in $RUN/fio.txt"
[ "$(grep -c 'IOPS.*IOPS.*IOPS.*IOPS.*IOPS' "$RUN/fio.txt")" -eq "$(echo "$modes" | wc -w)" ]
