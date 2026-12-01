#!/bin/bash
# requirement: R6.2
# needs: A
# threshold: with sound output on, the guest has a playback device, plays one second of silence without error, and its saved state restores
# checkpoint: C6
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
configure sound '{ output = true }'
start
cards=$(guest "aplay -l | grep -c '^card'")
played=no
if guest "aplay -q -d 1 -f S16_LE -r 48000 -c 2 /dev/zero"; then played=yes; fi
before=$(boot_id)
stop
start
after=$(boot_id)
restored=no
if [ "$before" = "$after" ]; then restored=yes; fi
restart_default
measured "playback devices $cards; played $played; restored with the sound device $restored"
[ "$cards" -ge 1 ] && [ "$played" = yes ] && [ "$restored" = yes ]
