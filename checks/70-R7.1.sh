#!/bin/bash
# requirement: R7.1
# needs: A
# threshold: text copied on the Mac pastes in the guest, and text copied in the guest is on the Mac, the same bytes within 500 ms each way
# checkpoint: C7
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

login_session
clipboard_ready

# Mac to guest: a loop in the guest, already running, sees the text.
text="from the Mac $RANDOM: ünïcödé"
session "until [ \"\$(wl-paste -n)\" = $(printf %q "$text") ]; do sleep 0.01; done" &
waiter=$!
sleep 2
start=$(milliseconds)
pasteboard set-text "$text"
wait "$waiter"
to_guest=$(($(milliseconds) - start))

# Guest to Mac: a poller on the Mac, already running, sees the text; the time includes the ssh
# connection that runs wl-copy.
text="from the guest $RANDOM: ünïcödé"
pasteboard wait-text "$text" 10 >"$RUN/seen" &
waiter=$!
sleep 1
start=$(milliseconds)
session "wl-copy $(printf %q "$text") </dev/null >/dev/null 2>&1"
wait "$waiter"
to_mac=$(($(cat "$RUN/seen") - start))
back=$(pasteboard get-text)

measured "Mac to guest ${to_guest} ms, guest to Mac ${to_mac} ms (with an ssh connection); bytes equal: $([ "$back" = "$text" ] && echo yes || echo no)"
[ "$to_guest" -le 500 ] && [ "$to_mac" -le 500 ] && [ "$back" = "$text" ]
