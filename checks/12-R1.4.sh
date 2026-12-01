#!/bin/bash
# requirement: R1.4
# needs: A
# threshold: 4 GiB through ssh at 500 MiB/s or more
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

seconds=$(elapsed guest head -c 4G /dev/zero)
rate=$(calc "int(4096 / $seconds)")
measured "$rate MiB/s (4 GiB in $seconds s)"
[ "$rate" -ge 500 ]
