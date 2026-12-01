#!/bin/bash
# requirement: R3.1
# needs: A
# threshold: free -b total within 1% of 2 GiB
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

total=$(memory_total)
measured "$total bytes"
[ "$(calc "(($total - 2147483648) ^ 2) ^ 0.5 <= 0.01 * 2147483648")" = 1 ]
