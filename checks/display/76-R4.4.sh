#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: Firefox under niri composites with hardware WebRender: its window's layer manager is `WebRender`, not `WebRender (Software)`, and its adapter names virgl
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

wait_for 60 guest "ls /run/user/1000/niri.*.sock" >/dev/null 2>&1 || true
guest "runuser -u scratch -- mkdir -p /tmp/firefox"
guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -1) runuser -u scratch -- niri msg action spawn -- firefox --marionette --remote-allow-system-access --profile /tmp/firefox about:support"
wait_for 60 guest "bash -c 'exec 3<>/dev/tcp/127.0.0.1/2828'" 2>/dev/null || true
sleep 10
# Marionette: length-prefixed JSON; the script runs in the browser's chrome context.
answer=$(guest bash -s <<'SCRIPT' || true
exec 3<>/dev/tcp/127.0.0.1/2828
reply() { local n; IFS= read -r -d : n <&3; head -c "$n" <&3; echo; }
send() { printf '%d:%s' "${#1}" "$1" >&3; reply; }
reply >/dev/null
send '[0,1,"WebDriver:NewSession",{}]' >/dev/null
send '[0,2,"Marionette:SetContext",{"value":"chrome"}]' >/dev/null
send '[0,3,"WebDriver:ExecuteScript",{"script":"const w = Services.wm.getMostRecentWindow(\"navigator:browser\"); const g = Cc[\"@mozilla.org/gfx/info;1\"].getService(Ci.nsIGfxInfo); return w.windowUtils.layerManagerType + \"; \" + g.adapterDescription;","args":[]}]'
SCRIPT
)
echo "$answer"
value=$(echo "$answer" | sed -n 's/.*"value":"\([^"]*\)".*/\1/p' | tail -1)
measured "${value:-no answer from Firefox}"
case "$value" in "WebRender; "*virgl*) ;; *) exit 1 ;; esac
