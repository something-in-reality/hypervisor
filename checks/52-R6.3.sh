#!/bin/bash
# requirement: R6.3
# needs: O
# threshold: clicks the guest plays return through the Mac's speaker and microphone within 80 ms (alsabat's round-trip latency)
# checkpoint: C6
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
configure sound '{ output = true, input = true }'
start
echo "Allow the microphone if macOS asks; set the volume to about half. The guest plays clicks for a few seconds."
guest "alsabat -P plughw:0,0 -C plughw:0,1 --roundtriplatency" | tail -8
restart_default
