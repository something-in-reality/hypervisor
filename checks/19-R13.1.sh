#!/bin/bash
# requirement: R13.1
# needs: A
# threshold: nproc equals hw.ncpu less two
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

cpus=$(guest nproc)
mac=$(sysctl -n hw.ncpu)
measured "guest $cpus, Mac $mac"
[ "$cpus" -eq $((mac - 2)) ]
