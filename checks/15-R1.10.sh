#!/bin/bash
# requirement: R1.10
# needs: A
# threshold: disk.raw is 8 GiB and the root file system grew past the image
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

size=$(stat -f %z "$DIR/disk.raw")
image=$(stat -f %z "$IMAGE")
root=$(guest df -B1 --output=size / | tail -1 | tr -d ' ')
measured "disk.raw $size bytes; root file system $root bytes from an image of $image bytes"
[ "$size" -eq 8589934592 ] && [ "$root" -gt "$image" ]
