#!/bin/bash
# requirement: R5.4
# needs: A
# threshold: three fingers moving across the touchpad, as the window sends them to vsock port 1025, reach libinput in the guest as a 3-finger swipe; a key press as KEY_A
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# One InputEvent: device (0 keyboard, 1 touchpad), type, code, value; 12 bytes little-endian.
ev() {
  perl -e 'print pack("vvvvl<", @ARGV)' "$@"
}
frame() { # x of three fingers at slots 0..2, y fixed
  for slot in 0 1 2; do
    ev 1 3 47 0 $slot; ev 1 3 53 0 $(($1 + slot * 2000)); ev 1 3 54 0 5000
  done
  ev 1 3 0 0 "$1"; ev 1 3 1 0 5000; ev 1 0 0 0 0
}
swipe() {
  for slot in 0 1 2; do ev 1 3 47 0 $slot; ev 1 3 57 0 $((slot + 100)); done
  ev 1 1 330 0 1; ev 1 1 334 0 1
  frame 2000
  for x in 2500 3000 3500 4000 4500 5000 5500 6000 6500 7000; do sleep 0.02; frame $x; done
  for slot in 0 1 2; do ev 1 3 47 0 $slot; ev 1 3 57 0 -1; done
  ev 1 1 330 0 0; ev 1 1 334 0 0; ev 1 0 0 0 0
  sleep 0.2
  ev 0 1 30 0 1; ev 0 0 0 0 0; ev 0 1 30 0 0; ev 0 0 0 0 0
}
guest "timeout 10 libinput debug-events --show-keycodes > /tmp/events.txt 2>&1 &"
sleep 1
# The agent's devices appear when the connection opens; libinput needs a moment to open them.
{ sleep 2; swipe; sleep 2; } | "$HV" connect "$CFG" 1025 || true
sleep 3
events=$(guest cat /tmp/events.txt)
echo "$events"
swipe=$(echo "$events" | grep -c 'GESTURE_SWIPE_BEGIN.*3' || true)
key=$(echo "$events" | grep -c 'KEY_A (30) pressed' || true)
measured "3-finger swipe begins: $swipe; KEY_A presses: $key"
[ "$swipe" -ge 1 ] && [ "$key" -ge 1 ]
