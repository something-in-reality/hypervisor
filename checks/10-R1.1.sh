#!/bin/bash
# requirement: R1.1
# needs: A
# threshold: median of 5 ssh round trips under 100 ms
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

times=$(for _ in 1 2 3 4 5; do elapsed guest true; done | sort -n)
median=$(echo "$times" | sed -n 3p)
measured "median $median s of $(echo "$times" | tr '\n' ' ')"
[ "$(calc "$median < 0.1")" = 1 ]
