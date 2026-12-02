#!/bin/bash
# requirement: R4.3
# needs: A
# threshold: measures, with one window: start to first frame (with the guest's kernel, initrd, userspace and niri), frames presented while foot scrolls and while glmark2 runs in a window of the panel's size, a key and a pointer move to the next frame, and a sample of the hypervisor while foot scrolls
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'restart_default' EXIT

now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time'; }
log=$RUN/hypervisor.log
# The log's lines from line `$1` on that match `$2`.
since() { tail -n +"$1" "$log" | grep -E "$2" || true; }
lines() { wc -l <"$log" | tr -d ' '; }
niri() {
  guest "NIRI_SOCKET=\$(ls /run/user/1000/niri.*.sock | head -n 1) runuser -u scratch -- niri msg action $*" >/dev/null
}
spawn() { niri spawn -- "$@"; }
niri_up() { guest "ls /run/user/1000/niri.*.sock" >/dev/null 2>&1; }

stop
configure displays 1
mark=$(lines)
began=$(now)
start
ssh_at=$(now)
wait_for 60 niri_up
niri_at=$(now)
first=$(since "$mark" 'first frame presented at' | head -n 1 | sed 's/.* at //')
echo "start: ssh after $(calc "$ssh_at - $began") s, niri socket after $(calc "$niri_at - $began") s, first frame after $(calc "${first:-0} - $began") s"
guest 'systemd-analyze 2>/dev/null | head -n 1; systemd-analyze blame 2>/dev/null | head -n 8'
guest "journalctl -b -o short-monotonic --no-pager | grep -m 3 -i -E 'niri' | cut -c1-140" || true

# A key and a pointer move after a second of nothing on the screen; the next frame's time comes
# from the hypervisor's log.
spawn foot
sleep 3
ev() { perl -e 'print pack("vvvvl<", @ARGV)' "$@"; }
mark=$(lines)
{
  sleep 3
  now >"$RUN/key.at"; ev 0 1 30 0 1; ev 0 0 0 0 0; ev 0 1 30 0 0; ev 0 0 0 0 0
  sleep 2
  now >"$RUN/pointer.at"; ev 2 2 0 0 40; ev 2 0 0 0 0
  sleep 2
} | "$HV" connect "$CFG" 1025 || true
frames=$(since "$mark" 'idle presented at' | sed 's/.* at //')
next() { for t in $frames; do [ "$(calc "$t > $1")" = 1 ] && { calc "($t - $1) * 1000"; return; }; done; echo none; }
key=$(next "$(cat "$RUN/key.at")")
pointer=$(next "$(cat "$RUN/pointer.at")")
echo "key to frame ${key} ms, pointer to frame ${pointer} ms"

# foot scrolling, with a sample of the hypervisor.
mark=$(lines)
spawn foot -e sh -c "'seq 1 100000000'"
sleep 2
pid=$(cat "$RUN/pid")
sample "$pid" 5 -file "$RUN/sample.txt" >/dev/null 2>&1 || echo "sample failed"
sleep 1
scroll=$(since "$mark" 'frames presented in' | tail -n 1 | sed 's/.*: //')
niri close-window || true
echo "foot scrolling: $scroll"

# glmark2 in a window of the panel's size.
mark=$(lines)
size=$(since 1 'display 0 is' | tail -n 1 | grep -o -E '[0-9]+x[0-9]+' | head -n 1)
spawn glmark2-es2-wayland --size "${size:-2560x1440}" --run-forever
sleep 12
glmark=$(since "$mark" 'frames presented in' | tail -n 1 | sed 's/.*: //')
niri close-window || true
echo "glmark2 windowed at ${size:-?}: $glmark"

echo "sample: $RUN/sample.txt"
head -n 60 "$RUN/sample.txt" 2>/dev/null | grep -E 'Call graph|Thread_|^ +[0-9]+ ' | head -n 30 || true
measured "first frame $(calc "${first:-0} - $began") s; key ${key} ms; pointer ${pointer} ms; scroll ${scroll:-none}; glmark2 ${glmark:-none}"
