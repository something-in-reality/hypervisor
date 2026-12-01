#!/bin/bash
# requirement: R6.1
# needs: O
# threshold: 3 s of `arecord` while the owner speaks has an RMS at least 10 times that of 2 s of quiet, and its playback is intelligible
# checkpoint: C6
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# Prints the RMS of the 16-bit samples of a raw file in the guest.
rms() {
  guest "od -An -v -td2 -w2 $1 | awk '{ s += \$1 * \$1 } END { printf \"%.1f\", NR ? sqrt(s / NR) : 0 }'"
}

stop
configure sound '{ output = true, input = true }'
start
echo "Allow the microphone if macOS asks. Stay quiet for 2 s."
guest "arecord -q -D hw:0,1 -d 2 -f S16_LE -r 48000 -c 1 -t raw /tmp/quiet.raw"
echo "Speak now, for 3 s."
guest "arecord -q -D hw:0,1 -d 3 -f S16_LE -r 48000 -c 1 -t raw /tmp/voice.raw"
echo "Playing it back."
guest "aplay -q -f S16_LE -r 48000 -c 1 -t raw /tmp/voice.raw"
quiet=$(rms /tmp/quiet.raw)
voice=$(rms /tmp/voice.raw)
restart_default
measured "RMS quiet $quiet, speaking $voice, ratio $(calc "$quiet > 0 ? $voice / $quiet : 0")"
