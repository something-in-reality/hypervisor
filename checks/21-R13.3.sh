#!/bin/bash
# requirement: R13.3
# needs: A
# threshold: openssl speed -multi <cpus> sha256 in the guest at least 0.85 of the Mac
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# Prints the 8192-byte column of `openssl speed` output, in 1000s of bytes per second.
rate() {
  awk 'tolower($1) == "sha256" { v = $6 } END { sub(/k$/, "", v); print v }'
}
mac=$(/usr/bin/openssl speed -multi "$(sysctl -n hw.ncpu)" sha256 2>/dev/null | rate)
# shellcheck disable=SC2016 # the guest's shell expands it
inside=$(guest 'openssl speed -multi "$(nproc)" sha256 2>/dev/null' | rate)
ratio=$(calc "$inside / $mac")
measured "guest ${inside}k, Mac ${mac}k per second at 8192 bytes, ratio $ratio"
[ "$(calc "$ratio >= 0.85")" = 1 ]
