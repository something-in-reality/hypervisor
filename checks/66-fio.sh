#!/bin/bash
# requirement: R9.1, R9.2
# needs: A
# threshold: fio (direct I/O, psync, queue depth 1, a 1 GiB file) in the guest and on the Mac on the same volume, ROUNDS times (default 3) interleaved; medians: the guest's sequential write and read in 1 MiB blocks at least 50% of the Mac's, random 4k read at least 25%, 4k writes with fsync each at least 40% of the Mac's (F_FULLFSYNC each); 4k writes with fdatasync each (one flush each) at most twice the Mac's F_FULLFSYNC rate
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'guest rm -f /root/fio || true; rm -f "$RUN/fio"' EXIT

mac_fio=$(nix build --no-link --print-out-paths nixpkgs#fio)/bin/fio
mac() { sh -c "$1"; }

# Prints the MiB/s and IOPS of one fio job on `file`, run by `on` with `fio`.
job() {
  $on "$fio --name=c9 --filename=$file --size=1G --direct=1 --ioengine=psync --minimal $*" |
    awk -F';' '{ printf "%d %d\n", ($7 + $48) / 1024, $8 + $49 }'
}

# Appends `<cell> <load> <new> <write> <read> <random> <fsync> <fdatasync>` to RUN/fio.txt: a new
# file's write, then write and read (MiB/s), random read, writes with fsync each and with
# fdatasync each (/s; macOS has no fdatasync: `-`). A failed job prints `error`.
cell() {
  local name=$1 load new write read random synced datasynced=-
  load=$(sysctl -n vm.loadavg | awk '{ print $2 }')
  $on "rm -f $file"
  [ "$on" = guest ] && guest fstrim /
  new=$(job --rw=write --bs=1M | cut -d' ' -f1) || new=error
  write=$(job --rw=write --bs=1M | cut -d' ' -f1) || write=error
  read=$(job --rw=read --bs=1M | cut -d' ' -f1) || read=error
  random=$(job --rw=randread --bs=4k --runtime=10 --time_based | cut -d' ' -f2) || random=error
  synced=$(job --rw=write --bs=4k --fsync=1 --runtime=10 --time_based | cut -d' ' -f2) || synced=error
  if [ "$on" = guest ]; then
    datasynced=$(job --rw=write --bs=4k --fdatasync=1 --runtime=10 --time_based | cut -d' ' -f2) ||
      datasynced=error
  fi
  echo "$name $load $new $write $read $random $synced $datasynced" | tee -a "$RUN/fio.txt"
  $on "rm -f $file" || true
}

: >"$RUN/fio.txt"
for _ in $(seq "${ROUNDS:-3}"); do
  on=mac fio=$mac_fio file=$RUN/fio cell mac
  on=guest fio=fio file=/root/fio cell guest
done

# Each column's median and range over the rounds, per cell; then the factors. The fsync bound is
# 40%: an ext4 fsync on virtio-blk (no FUA) is two full syncs on the Mac, fio's fsync there one,
# so half the Mac's rate is the ceiling, and seven runs measured 45 to 58%.
awk '
  function stat(col,   n, i, j, v, t) {
    n = split(values[name, col], v, " ")
    for (i = 2; i <= n; i++) for (j = i; j > 1 && v[j - 1] + 0 > v[j] + 0; j--) { t = v[j]; v[j] = v[j - 1]; v[j - 1] = t }
    median[name, col] = v[int((n + 1) / 2)]
    return (n > 1 ? v[int((n + 1) / 2)] " [" v[1] "-" v[n] "]" : v[1])
  }
  { for (c = 2; c <= 8; c++) values[$1, c] = values[$1, c] " " $c }
  END {
    for (k = 1; k <= 2; k++) { name = (k == 1 ? "mac" : "guest")
      printf "%s: new %s, write %s, read %s MiB/s, random %s, fsync %s%s /s, load %s; ",
        name, stat(3), stat(4), stat(5), stat(6), stat(7), (k == 2 ? ", fdatasync " stat(8) : ""), stat(2) }
    for (c = 3; c <= 7; c++) factor[c] = median["guest", c] / median["mac", c]
    flushes = median["guest", 8] / median["mac", 7]
    printf "guest/mac: write %.2f, read %.2f, random %.2f, fsync %.2f; fdatasync/F_FULLFSYNC %.2f\n",
      factor[4], factor[5], factor[6], factor[7], flushes
    exit !(factor[4] >= 0.5 && factor[5] >= 0.5 && factor[6] >= 0.25 && factor[7] >= 0.4 && flushes <= 2)
  }
' "$RUN/fio.txt" >"$RUN/summary.txt" && passed=1 || passed=0
measured "$(cat "$RUN/summary.txt")"
[ "$passed" = 1 ] && ! grep -q error "$RUN/fio.txt"
