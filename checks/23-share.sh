#!/bin/bash
# requirement: R1.10
# needs: A
# threshold: a missing share directory is created; the share is one virtio-fs device under belmont's tag, readable in the guest
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

share=$RUN/share
stop
printf '\n[[share]]\npath = "%s"\n' "$share" >>"$CFG"
start
echo "$NAME" >"$share/from-mac"
tag=$(printf %s "$share" | shasum -a 256 | cut -c1-36)
inside=$(guest "mkdir -p /mnt/share && mount -t virtiofs $tag /mnt/share && cat /mnt/share/from-mac")
devices=$(guest lspci -n | grep -c 1af4:105a)
restart_default
measured "tag $tag; read in the guest: $inside; virtio-fs devices $devices"
[ "$inside" = "$NAME" ] && [ "$devices" = 1 ]
