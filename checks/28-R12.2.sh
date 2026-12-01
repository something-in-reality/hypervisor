#!/bin/bash
# requirement: R12.2
# needs: A
# threshold: within 60 s the guest's `test_battery/capacity` is within 1 of the percentage `pmset -g batt` prints, and `test_ac/online` is 1 exactly when the Mac draws from AC Power
# checkpoint: C10
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

batt=$(pmset -g batt)
percent=$(printf '%s\n' "$batt" | sed -n 's/.*[[:space:]]\([0-9]*\)%;.*/\1/p' | head -1)
ac=0
if printf '%s\n' "$batt" | head -1 | grep -q "'AC Power'"; then ac=1; fi
supplies() {
  guest cat /sys/class/power_supply/test_battery/capacity /sys/class/power_supply/test_ac/online \
    | tr '\n' ' '
}
matches() {
  set -- $(supplies)
  [ "$2" = "$ac" ] && [ "$(calc "$1 - $percent <= 1 && $percent - $1 <= 1")" = 1 ]
}
took=$(elapsed wait_for 60 matches) || took=none
measured "Mac ${percent}% ac $ac; guest capacity and ac: $(supplies); after $took s"
[ "$took" != none ]
