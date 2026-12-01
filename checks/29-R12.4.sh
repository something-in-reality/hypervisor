#!/bin/bash
# requirement: R12.4
# needs: A
# threshold: `notify-send` in the guest reaches the hypervisor (its log names the application) within 5 s; showing it on the Mac waits for the owner's permission (O)
# checkpoint: C10
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

app=check-$$
server=$(guest "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/0/bus XDG_RUNTIME_DIR=/run/user/0
  notify-send -a $app 'from the guest' R12.4 && busctl --user status org.freedesktop.Notifications | sed -n 's|^Exe=.*/||p'")
arrived() {
  grep -q "notification from \`$app\`" "$RUN/hypervisor.log"
}
took=$(elapsed wait_for 10 arrived) || took=none
measured "server $server; in the hypervisor's log after $took s"
[ "$server" = hypervisor-agent ] && [ "$took" != none ] && [ "$(calc "$took <= 5")" = 1 ]
