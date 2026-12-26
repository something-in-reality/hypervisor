# mac.sh <action> [argument…]: gputest's hands on the Mac, run in the directory `session::MAC` there.
#
#   app                      builds the scratch app from `source`; its path
#   start <seconds> <image> <app> [VAR=value…]
#                            the test guest from a clone of <image>, run by <app> with the variables,
#                            display 0 open, for at most <seconds>: `started`; `up` if it runs already;
#                            `other …` if one with another image, app or variables does
#   stop                     the test guest stopped and removed
#   open                     a display opened; the answer of the guest's process
#   close <n>                display <n> closed; the answer
#   layout                   the last layout of the guest's outputs that its process logged
#   snapshot                 the next frame, as a PNG file; nothing after 5 s without one
#   copy <kind>              a new text, picture or file (and a folder) on the scratch app's pasteboard; what it is
#   paste <kind>             what the pasteboard holds of that kind
#   secret                   a file's path and what it holds, a new secret
#   window <seconds>         `<start> <end> <pid> <load> <hz>`, then parts that lines `--- gputest ---`
#                            divide: the processes and the kernel's objects by class, each at the start
#                            and at the end, the memory of the guest's processes, and what the
#                            presenters recorded meanwhile
#   native <package> <seconds>
#                            the flake output <package> of `source`, run for at most <seconds>
#
# A guest and a native program hold the Mac's lock for scratch guests while they run; an action that
# waited for it in vain exits with lockf's 75. Without `HYPERVISOR_TEST_SCREEN` the display is a window,
# which needs a Mac that nobody uses: `start` exits with 69 if somebody does, and the guest ends at the
# first touch.
set -eu
export HYPERVISOR_HOME="$PWD/home"
GUEST=home/gputest
LOCK="/usr/bin/lockf -k -t 120 /tmp/hypervisor-mac.lock"
BUILD="--max-jobs 1 --cores 4"

program() { echo "$(cat app 2>/dev/null || echo none)/Contents/MacOS/hypervisor"; }
pid() { pgrep -f "^$(program) run gputest$"; }
ask() { printf '%s\n' "$1" | /usr/bin/nc -U $GUEST/control.sock; }
fail() { echo "$1" >&2; exit "${2:-1}"; }
# Whether nobody has touched the Mac for 15 minutes, it is unlocked, and its displays may sleep.
unused() {
  idle=$(ioreg -r -d 4 -c IOHIDSystem | sed -n 's/.*"HIDIdleTime" = \([0-9]*\)$/\1/p' | head -1)
  [ "$idle" -gt 900000000000 ] &&
    ! ioreg -n Root -d 1 | grep -q '"CGSSessionScreenIsLocked"=Yes' &&
    ! pmset -g assertions | grep -q '^ *PreventUserIdleDisplaySleep *[1-9]'
}

app() {
  installed=$(nix run $BUILD "path:$PWD/source#install" -- \
    --identity "$PWD/identity.pem" --destination "$PWD" --test scratch)
  printf '%s\n' "$installed" | tail -1
}

start() {
  seconds=$1 image=$2 app=$3
  shift 3
  what="$image $app $*"
  if pid >/dev/null; then
    [ "$(cat what)" = "$what" ] && echo up || echo "other $(cat what)"
    return
  fi
  free=$(memory_pressure | sed -n 's/.*free percentage: \([0-9]*\)%.*/\1/p')
  [ "${free:-0}" -gt 25 ] || fail "only $free% of the Mac's memory is free"
  case "$*" in *HYPERVISOR_TEST_SCREEN=*) windowed= ;; *) windowed=1 ;; esac
  [ -z "$windowed" ] || unused || fail "somebody uses the Mac" 69
  rm -rf $GUEST snap.png record
  mkdir -p $GUEST
  cp -c "$image" $GUEST/disk.raw
  chmod 600 $GUEST/disk.raw
  printf 'memory = "4GiB"\ndisk_size = "16GiB"\nsound = { output = false, input = false }\n' >$GUEST/config.toml
  echo "$what" >"$PWD/what"
  echo "$app" >app
  set -- "HYPERVISOR_HOME=$HYPERVISOR_HOME" "HYPERVISOR_SNAPSHOT=$PWD/snap.png" "HYPERVISOR_RECORD=$PWD/record" "$@"
  for variable; do
    shift
    set -- "$@" --env "$variable"
  done
  # `open` runs the app in the login session, scheduled as an app is, and ends when the app does.
  (trap '' HUP; exec $LOCK /usr/bin/open -n -g -W "$@" "$app" --args run gputest) </dev/null >/dev/null 2>open.log &
  opener=$!
  until [ -S $GUEST/control.sock ] && ask '"state"' >/dev/null; do
    kill -0 $opener 2>/dev/null || {
      status=0
      wait $opener || status=$?
      cat open.log $GUEST/hypervisor.log >&2 2>/dev/null || true
      [ $status -eq 75 ] && exit 75 || exit 1
    }
    sleep 0.1
  done
  ask '"display"' >/dev/null
  mine=$(pid)
  (
    trap '' HUP
    end=$(($(date +%s) + seconds))
    while [ "$(date +%s)" -lt $end ] && { [ -z "$windowed" ] || unused; }; do sleep 1; done
    [ "$(pid)" = "$mine" ] || exit 0
    [ -z "$windowed" ] || ask '{"close":0}'
    "$(program)" stop gputest
  ) </dev/null >/dev/null 2>&1 &
  echo started
}

stop() {
  if pid >/dev/null; then "$(program)" stop gputest; fi
  rm -rf $GUEST clip secret "$(dirname "$(cat app 2>/dev/null)")/home/Downloads"
}

snapshot() {
  rm -f snap.png
  n=0
  until [ -e snap.png ]; do
    sleep 0.05
    n=$((n + 1))
    [ $n -le 100 ] || return 0
  done
  cat snap.png
}

# A script on the scratch app's pasteboard `p`; what it answers.
pasteboard() {
  osascript -l JavaScript -e "ObjC.import(\"AppKit\"); const p = \$.NSPasteboard.pasteboardWithName(\"local.hypervisor.scratch\"); $1"
}
hash() { shasum -a 256 | cut -d" " -f1; }

# What `copy` puts on the pasteboard comes 300 ms after the clearing, so that the app looks at it in between.
clear='p.clearContents; $.NSThread.sleepForTimeInterval(0.3);'
copy() {
  file="$PWD/clip/a file"
  mkdir -p clip
  head -c 300000 /dev/urandom >"$file"
  sum=$(hash <"$file")
  case $1 in
    text)
      pasteboard "$clear p.setStringForType(\"from the Mac, ü $sum\", \$.NSPasteboardTypeString)" >&2
      echo "from the Mac, ü $sum" ;;
    picture)
      pasteboard "$clear p.setDataForType(\$.NSData.dataWithContentsOfFile(\"$file\"), \$.NSPasteboardTypePNG)" >&2
      echo "$sum" ;;
    file)
      pasteboard "$clear p.writeObjects(\$([\"$file\", \"$PWD/clip\"].map(path => \$.NSURL.fileURLWithPath(path))))" >&2
      echo "a file $sum" ;;
  esac
}

paste() {
  case $1 in
    text) pasteboard "p.stringForType(\$.NSPasteboardTypeString).js" ;;
    picture)
      mkdir -p clip
      pasteboard "p.dataForType(\$.NSPasteboardTypePNG).writeToFileAtomically(\"$PWD/clip/pasted\", true)" >/dev/null
      hash <clip/pasted ;;
    file)
      pasteboard "p.pasteboardItems.js.map(item => \$.NSURL.URLWithString(item.stringForType(\$.NSPasteboardTypeFileURL)).path.js).join(\"\\n\")" |
        while read -r file; do echo "$(basename "$file") $(hash <"$file")"; done ;;
  esac 2>&1 || true
}

secret() {
  head -c 16 /dev/urandom | hash >secret
  echo "$PWD/secret"
  cat secret
}

now() { perl -MTime::HiRes=time -e 'printf "%.6f", time'; }
counts() {
  ps -A -o pid=,ppid=,etime=,time=,comm=
  echo "--- gputest ---"
  ioclasscount
}

window() {
  before=$(counts)
  first=$(wc -l <record)
  start=$(now)
  sleep "$1"
  last=$(wc -l <record)
  end=$(now)
  after=$(counts; sleep 0.5; ioclasscount)
  ours=$(pid)
  hz=$(sed -n 's/^display 0.* at \([0-9]*\) Hz$/\1/p' $GUEST/hypervisor.log | tail -1)
  echo "$start $end $ours $(sysctl -n vm.loadavg | cut -d' ' -f2) $hz"
  for part in "$before" "$after"; do
    echo "$part"
    echo "--- gputest ---"
  done
  for process in $ours $(pgrep -P "$ours") $(pgrep -P "$ours" | xargs -n1 pgrep -P); do
    footprint -p "$process" | sed -n 's/^ *phys_footprint: //p'
  done
  echo "--- gputest ---"
  sed -n "$((first + 1)),${last}p" record
}

# launchd runs the program in the login session at an app's priority, which a program started from
# here does not have.
native() {
  label=local.hypervisor.gputest.native
  built=$(nix build --no-link --print-out-paths $BUILD "path:$PWD/source#$1")
  rm -f native.status
  cat >native.plist <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>$label</string>
<key>ProcessType</key><string>Interactive</string>
<key>RunAtLoad</key><true/>
<key>ProgramArguments</key><array><string>/bin/sh</string><string>-c</string>
<string>$LOCK /usr/bin/perl -e 'alarm shift; exec @ARGV' $2 $built/bin/$1; echo \$? &gt; native.status</string></array>
<key>WorkingDirectory</key><string>$PWD</string>
<key>StandardOutPath</key><string>$PWD/native.out</string>
<key>StandardErrorPath</key><string>$PWD/native.err</string>
</dict></plist>
PLIST
  : >native.out
  : >native.err
  launchctl bootout "gui/$(id -u)/$label" 2>/dev/null || true
  launchctl bootstrap "gui/$(id -u)" native.plist
  n=0
  until [ -s native.status ] || [ $n -gt $((($2 + 130) * 5)) ]; do
    sleep 0.2
    n=$((n + 1))
  done
  launchctl bootout "gui/$(id -u)/$label" 2>/dev/null || true
  cat native.out
  cat native.err >&2
  return "$(cat native.status 2>/dev/null || echo 1)"
}

action=$1
shift
case $action in
  open) ask '"display"' ;;
  close) ask "{\"close\":$1}" ;;
  layout) grep '^layout: ' $GUEST/hypervisor.log | tail -1 ;;
  *) "$action" "$@" ;;
esac
