#!/bin/bash
# requirement: R3.1
# needs: A
# threshold: lsmem total online memory is 2 GiB (free -b total reported)
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

online=$(guest lsmem -b --summary=only | sed -n 's/^Total online memory: *//p')
total=$(memory_total)
measured "online $online bytes; free -b total $total bytes, $(calc "int($total * 1000 / 2147483648) / 10")% of 2 GiB"
[ "$online" -eq 2147483648 ]
