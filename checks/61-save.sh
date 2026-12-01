#!/bin/bash
# requirement: C9 unused save
# needs: A
# threshold: a guest saved during writes whose save is not used (the disk touched) boots with journal replay only, every fsynced record on disk, and at most 1 s of the writes that were not fsynced lost
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# As 60-kill, with the stop that saves in place of the kill, and the disk touched so the next
# start boots instead of restoring. The stop syncs the guest before saving, so only what the
# second writer wrote between that sync and the save is lost.
guest 'rm -f /root/synced /root/unsynced; touch /root/synced /root/unsynced; sync'
id=$(boot_id)
# shellcheck disable=SC2016 # the guest's shell expands
$GUEST 'i=0; while :; do echo $i >>/root/synced; sync /root/synced; echo $i; i=$((i+1)); done' \
  </dev/null >"$RUN/synced.acked" 2>/dev/null &
synced=$!
# shellcheck disable=SC2016 # the guest's shell expands
$GUEST 'i=0; while :; do echo $i >>/root/unsynced; echo $i; i=$((i+1)); done' \
  </dev/null >"$RUN/unsynced.acked" 2>/dev/null &
unsynced=$!
sleep 30
seconds=$(elapsed stop)
saved=no
if [ -e "$DIR/machine.vzsave" ]; then saved=yes; fi
kill "$synced" "$unsynced" 2>/dev/null || true
wait "$synced" "$unsynced" 2>/dev/null || true
touch "$DIR/disk.raw"
start
booted=no
if [ "$(boot_id)" != "$id" ]; then booted=yes; fi

acked() { awk 'END { print $1 + 0 }' "$RUN/$1.acked"; }
# The records out of sequence, the last record, and the lines that are not records (a crash can
# leave a file's tail as NUL bytes); a last line cut short by the stop is not counted.
# shellcheck disable=SC2016 # awk expands
check='function check(v) { if (v ~ /^[0-9]+$/) { bad += v != n; n = v + 1; last = v } else other++ }
  { if (NR > 1) check(p); p = $0 }
  END { if (NR && (p !~ /^[0-9]+$/ || p == n)) check(p); print bad + 0, last + 0, other + 0 }'
held() { guest "awk '$check' /root/$1"; }
read -r s_bad s_last s_other <<<"$(held synced)"
read -r _ u_last u_other <<<"$(held unsynced)"
s_acked=$(acked synced)
u_acked=$(acked unsynced)

lines=$(guest "journalctl -b -o cat | grep -iE 'fsck|EXT4-fs|FAT-fs|recover' || true")
printf '%s\n' "$lines"
repairs=$(printf '%s\n' "$lines" | grep -ciE 'modified|fix|repair|corrupt|error|dirty' || true)
measured "stopped in $seconds s, saved $saved, booted $booted; fsynced: acked $s_acked, last held $s_last, $s_bad out of sequence, $s_other other lines; not fsynced: acked $u_acked, last held $u_last ($((u_acked - u_last)) lost), $u_other other lines; $repairs file-system lines naming a repair"
# The second writer's rate: the records it wrote in its 30 s.
second=$((u_acked / 30))
[ $((u_acked - u_last)) -le "$second" ] && [ "$saved" = yes ] && [ "$booted" = yes ] && [ "$s_bad" -eq 0 ] && [ "$s_other" -eq 0 ] && [ "$s_last" -ge "$s_acked" ] && [ "$repairs" -eq 0 ]
