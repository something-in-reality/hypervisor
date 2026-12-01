#!/bin/bash
# requirement: C9 guest disk full
# needs: A
# threshold: with the root file system full (a write fails with ENOSPC), ssh still logs in; after the fill is deleted, writes succeed and systemctl is-system-running answers running
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'guest "rm -f /fill-* /root/probe" || true' EXIT

# Fills the root with allocated, unwritten extents (nothing is written to the Mac's file): 1 GiB
# files, then 1 MiB and 4 KiB files, until fallocate fails.
# shellcheck disable=SC2016 # the guest's shell expands
guest 'i=0; for size in 1G 1M 4K; do while fallocate -l $size /fill-$i 2>/dev/null; do i=$((i+1)); done; done'
full=$(guest 'df --output=avail,pcent / | tail -n 1')
error=$(guest '{ echo x >/root/probe; } 2>&1 || true')
login=$(elapsed guest true) || login=none
state=$(guest systemctl is-system-running || true)

guest 'rm -f /fill-*'
written=no
if guest 'echo x >/root/probe && sync /root/probe'; then written=yes; fi
after=$(guest systemctl is-system-running --wait || true)
measured "full ($full) with '$error'; ssh login $login s, state $state; after deleting: write $written, state $after"
[ "$login" != none ] && [ "$written" = yes ] && [ "$after" = running ]
