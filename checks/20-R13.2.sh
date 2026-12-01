#!/bin/bash
# requirement: R13.2
# needs: A
# threshold: one thread of SHA-256 in the guest takes at most 1.15 times the Mac's time (8192-byte blocks)
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# The 8192-byte column of `openssl speed`, in thousands of bytes per second.
rate() { tail -1 | awk '{ sub(/k$/, "", $6); print $6 }'; }
mac=$(/usr/bin/openssl speed -evp sha256 2>/dev/null | rate)
guest=$(guest 'openssl speed -evp sha256 2>/dev/null' | rate)
ratio=$(calc "$mac / $guest")
measured "guest ${guest}k, Mac ${mac}k bytes per second; the guest takes $ratio times the Mac's time"
[ "$(calc "$ratio <= 1.15")" = 1 ]
