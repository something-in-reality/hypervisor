#!/bin/bash
# requirement: R9.3
# needs: A
# threshold: with discard allowed on a 64 GiB root holding known files: after deleting half, three fstrim rounds while files are written and churned under CPU load, and a cache drop, every file's checksum matches (the system's store included), no EXT4-fs error is logged, and a full e2fsck of the root at the next boot reports nothing beyond its summary
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'restart_default' EXIT

stop
configure disk_size '"64GiB"'
start

# The guest module refuses discards; the check allows them again for this boot, up to the
# largest limit the block layer takes from user space (4 GiB less a sector; the device's is 8 GiB).
guest 'q=/sys/block/vda/queue; [ "$(cat $q/discard_max_bytes)" != 0 ] || echo 4294966784 >$q/discard_max_bytes'
echo "discard_max_bytes $(guest cat /sys/block/vda/queue/discard_max_bytes), root $(guest "df -h / | tail -n 1")"

guest 'bash -s' <<'EOF'
set -eu
D=/data
rm -rf $D /run/trim
mkdir -p $D/new $D/churn /run/trim
cd /run/trim
find /nix/store -type f -print0 | xargs -0 sha256sum >store.sums
# 40,000 small files of 1 to 64 KiB in 200 directories, and 4 files of 1 GiB (the Mac's free space bounds the run).
for d in $(seq 200); do
  mkdir $D/s$d
  for f in $(seq 200); do head -c $(((RANDOM % 64 + 1) * 1024)) /dev/urandom >$D/s$d/$f; done
done
for f in $(seq 4); do dd if=/dev/urandom of=$D/big$f bs=1M count=1024 status=none; done
sync
find $D -type f -print0 | sort -z | xargs -0 sha256sum >all.sums
awk 'NR % 2 == 0 { print $2 }' all.sums | xargs rm -f
awk 'NR % 2 == 1' all.sums >kept.sums
sync
echo "written $(wc -l <all.sums) files, kept $(wc -l <kept.sums); $(df -h / | tail -n 1)"

# Tracked writes, untracked churn that frees blocks for the next round, and CPU load.
end=$((SECONDS + 75))
(i=0; while [ $SECONDS -lt $end ]; do
  i=$((i + 1)); head -c $(((RANDOM % 256 + 1) * 4096)) /dev/urandom >$D/new/$i; sha256sum $D/new/$i >>new.sums
done) &
(i=0; while [ $SECONDS -lt $end ]; do
  i=$((i + 1)); head -c $(((RANDOM % 256 + 1) * 4096)) /dev/urandom >$D/churn/$i; rm -f $D/churn/$((i - 3))
done) &
stress-ng --cpu 4 --timeout 75 >/dev/null 2>&1 &
for round in 1 2 3; do echo "fstrim $round: $(fstrim -v /)"; sleep 20; done
wait
sync
echo 3 >/proc/sys/vm/drop_caches
echo "tracked new files $(wc -l <new.sums)"
bad=$(cat kept.sums new.sums store.sums | sha256sum -c --quiet 2>&1 | grep -c . || true)
echo "checksum mismatches: $bad"
cat kept.sums new.sums store.sums | sha256sum -c --quiet 2>&1 | head -n 10 || true
EOF

errors=$(guest 'journalctl -k -b | grep -c "EXT4-fs error"' || true)
bad=$(guest 'cd /run/trim && cat kept.sums new.sums store.sums | sha256sum -c --quiet 2>&1 | grep -c .' || true)

# A full check of the root at the next cold boot: its mount count above the maximum makes the
# initrd's e2fsck check it all.
guest 'tune2fs -c 1 -C 1000 /dev/disk/by-partlabel/root >/dev/null'
stop
touch "$DIR/disk.raw"
start
guest 'tune2fs -c -1 /dev/disk/by-partlabel/root >/dev/null'
fsck=$(guest "journalctl -b 0 -o cat -t systemd-fsck | grep '^root: '" || true)
printf '%s\n' "$fsck"
forced=$(echo "$fsck" | grep -c 'check forced' || true)
problems=$(echo "$fsck" | grep -v -c -E 'check forced|files \(.*\), [0-9]+/[0-9]+ blocks|: clean, ' || true)
measured "checksum mismatches $bad, EXT4-fs errors $errors, full fsck at boot $forced with $problems lines beyond its summary"
[ "$bad" = 0 ] && [ "$errors" = 0 ] && [ "$forced" = 1 ] && [ "$problems" = 0 ]
