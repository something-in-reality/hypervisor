#!/bin/bash
# requirement: C9 kill
# needs: A
# threshold: after kill -9 of the hypervisor during writes, the root file system mounts with journal replay only and every fsynced record is on disk
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# Two writers append numbered records, one fsyncing each record before printing its number, one
# not; each number printed has reached the Mac. After 10 s the hypervisor is killed and started
# again.
guest 'rm -f /root/synced /root/unsynced; touch /root/synced /root/unsynced; sync'
# shellcheck disable=SC2016 # the guest's shell expands
$GUEST 'i=0; while :; do echo $i >>/root/synced; sync /root/synced; echo $i; i=$((i+1)); done' \
  </dev/null >"$RUN/synced.acked" 2>/dev/null &
synced=$!
# shellcheck disable=SC2016 # the guest's shell expands
$GUEST 'i=0; while :; do echo $i >>/root/unsynced; echo $i; i=$((i+1)); done' \
  </dev/null >"$RUN/unsynced.acked" 2>/dev/null &
unsynced=$!
sleep 10
kill -9 "$(cat "$RUN/pid")"
wait_for 10 test -s "$RUN/status"
kill "$synced" "$unsynced" 2>/dev/null || true
wait "$synced" "$unsynced" 2>/dev/null || true
start

# The last number the Mac received from each writer, and what the guest's file holds: its record
# count, the records out of sequence, and its last record.
acked() { awk 'END { print $1 + 0 }' "$RUN/$1.acked"; }
held() { guest "awk 'NR - 1 != \$1 { bad++ } END { print NR, bad + 0, \$1 + 0 }' /root/$1"; }
read -r s_count s_bad s_last <<<"$(held synced)"
read -r u_count _ u_last <<<"$(held unsynced)"
s_acked=$(acked synced)
u_acked=$(acked unsynced)

lines=$(guest "journalctl -b -o cat | grep -iE 'fsck|EXT4-fs|FAT-fs|recover' || true")
printf '%s\n' "$lines"
repairs=$(printf '%s\n' "$lines" | grep -ciE 'modified|fix|repair|corrupt|error|dirty' || true)
measured "fsynced: acked $s_acked, held $s_count ($s_bad out of sequence); not fsynced: acked $u_acked, held $u_count, lost $((u_acked - u_last)); $repairs file-system lines naming a repair"
[ "$s_bad" -eq 0 ] && [ "$s_last" -ge "$s_acked" ] && [ "$repairs" -eq 0 ]
