#!/bin/bash
# requirement: C9 kill
# needs: A
# threshold: after kill -9 of the hypervisor during writes, the root file system mounts with journal replay only and every fsynced record is on disk
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# Two writers append numbered records, one fsyncing each record before printing its number, one
# not; the Mac keeps every number printed. After 30 s the hypervisor is killed and started again.
guest 'rm -f /root/synced /root/unsynced; touch /root/synced /root/unsynced; sync'
# shellcheck disable=SC2016 # the guest's shell expands
$GUEST 'i=0; while :; do echo $i >>/root/synced; sync /root/synced; echo $i; i=$((i+1)); done' \
  </dev/null >"$RUN/synced.acked" 2>/dev/null &
synced=$!
# shellcheck disable=SC2016 # the guest's shell expands
$GUEST 'i=0; while :; do echo $i >>/root/unsynced; echo $i; i=$((i+1)); done' \
  </dev/null >"$RUN/unsynced.acked" 2>/dev/null &
unsynced=$!
sleep 30
kill -9 "$(cat "$RUN/pid")"
wait_for 10 test -s "$RUN/status"
kill "$synced" "$unsynced" 2>/dev/null || true
wait "$synced" "$unsynced" 2>/dev/null || true
start

# The last whole number the Mac received from each writer (the one before its last line).
acked() { awk '{ if (NR > 1) a = p; p = $1 } END { print a + 0 }' "$RUN/$1.acked"; }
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
measured "fsynced: acked $s_acked, last held $s_last, $s_bad out of sequence, $s_other other lines; not fsynced: acked $u_acked, last held $u_last ($((u_acked - u_last)) lost), $u_other other lines; $repairs file-system lines naming a repair"
[ "$s_bad" -eq 0 ] && [ "$s_other" -eq 0 ] && [ "$s_last" -ge "$s_acked" ] && [ "$repairs" -eq 0 ]
