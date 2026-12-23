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
#   window <seconds>         what the presenters record meanwhile, after `<start> <end> <pid> <load>`
#                            and the listings of `ps` at the start and the end
#   native <package> <seconds>
#                            the flake output <package> of `source`, run for at most <seconds>
#
# A guest and a native program hold the Mac's lock for scratch guests while they run; an action that
# waited for it in vain exits with lockf's 75.
set -eu
export HYPERVISOR_HOME="$PWD/home"
GUEST=home/gputest
LOCK="/usr/bin/lockf -k -t 120 /tmp/hypervisor-mac.lock"
BUILD="--max-jobs 1 --cores 4"

program() { echo "$(cat app 2>/dev/null || echo none)/Contents/MacOS/hypervisor"; }
pid() { pgrep -f "^$(program) run gputest$"; }
ask() { printf '%s\n' "$1" | /usr/bin/nc -U $GUEST/control.sock; }
fail() { echo "$1" >&2; exit "${2:-1}"; }

app() {
  nix run $BUILD "path:$PWD/source#install" -- \
    --identity "$PWD/identity.pem" --destination "$PWD" --test scratch | tail -1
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
  "$(program)" display gputest
  mine=$(pid)
  (trap '' HUP; sleep "$seconds"; [ "$(pid)" = "$mine" ] && "$(program)" stop gputest) </dev/null >/dev/null 2>&1 &
  echo started
}

stop() {
  if pid >/dev/null; then "$(program)" stop gputest; fi
  rm -rf $GUEST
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

now() { perl -MTime::HiRes=time -e 'printf "%.6f", time'; }
processes() { ps -A -o pid=,ppid=,etime=,time=,comm=; }

window() {
  before=$(processes)
  first=$(wc -l <record)
  start=$(now)
  sleep "$1"
  last=$(wc -l <record)
  end=$(now)
  after=$(processes)
  echo "$start $end $(pid) $(sysctl -n vm.loadavg | tr -d '{}')"
  printf '%s\n' "$before" "--- gputest ---" "$after" "--- gputest ---"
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
