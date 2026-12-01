#!/bin/bash
# requirement: R7.4
# needs: A
# threshold: one copy on either side gives one changeCount step on the Mac and one selection event in the guest
# checkpoint: C7
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# Prints the steps of the Mac's changeCount and the guest's selection events during `command…`
# and the 2 s after it.
count() {
  local before
  session ": >/tmp/events"
  before=$(pasteboard count)
  "$@"
  sleep 2
  echo "$(($(pasteboard count) - before)) $(guest "wc -l </tmp/events")"
}

copy_in_guest() {
  session "wl-copy 'from the guest $RANDOM' </dev/null >/dev/null 2>&1"
}

login_session
clipboard_ready
watcher=$(session "wl-paste --watch sh -c 'cat >/dev/null; echo selection >>/tmp/events' </dev/null >/dev/null 2>&1 & echo \$!")
sleep 1
mac=$(count pasteboard set-text "from the Mac $RANDOM")
guest_copy=$(count copy_in_guest)
guest "kill $watcher"

measured "copy on the Mac: changeCount steps and guest selection events ${mac% *}, ${mac#* }; copy in the guest: ${guest_copy% *}, ${guest_copy#* }"
[ "$mac" = "1 1" ] && [ "$guest_copy" = "1 1" ]
