#!/bin/bash
# requirement: C9 clone
# needs: A
# threshold: cp -c of a saved guest's disk.raw, and of a 200 GiB sparse file, each takes under 1 s; the guest restores from its save afterwards
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

clone=$RUN/clone
trap 'rm -rf "$clone"' EXIT
mkdir -p "$clone"

id=$(boot_id)
stop
image=$(elapsed cp -c "$DIR/disk.raw" "$clone/disk.raw")
usage=$(du -k "$DIR/disk.raw" | cut -f1)
mkfile -n 200g "$clone/big.raw"
big=$(elapsed cp -c "$clone/big.raw" "$clone/big-clone.raw")
rm -f "$clone/big.raw" "$clone/big-clone.raw"
start
restored=no
if [ "$(boot_id)" = "$id" ]; then restored=yes; fi
measured "disk.raw ($usage KiB used) cloned in $image s; a 200 GiB sparse file in $big s; restored afterwards $restored"
[ "$(calc "$image < 1 && $big < 1")" = 1 ] && [ "$restored" = yes ]
