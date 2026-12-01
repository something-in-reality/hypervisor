#!/bin/bash
# fallback.sh <guest name> <minutes> [<answers command> <stop command> <restore command>]
#
# Watches a guest across a switch of the program that runs it, and puts the Mac's previous system
# generation back if the guest does not answer again in time. It waits until the guest stops
# answering (at most 10 minutes), then polls the answers command every 5 s. If the guest answers
# within <minutes>, it exits 0. Otherwise it runs the stop command, waits 5 s, runs the restore
# command, polls up to 5 minutes more, logs whether the guest came back, and exits 1.
#
# Each command is one string run with `sh -c`. Defaults:
#   answers  one ping of the address macOS's DHCP server leased to the guest's MAC (`02`, then the
#            first five bytes of the SHA-256 of its name), which needs neither belmont's daemon
#            nor sshd in the guest;
#   stop     `launchctl bootout gui/<uid>/$LABEL` (LABEL is then required);
#   restore  what belmont's switch does and its sudoers rule allows: set the system profile to
#            PREVIOUS with PREVIOUS's own `nix-env`, then run `PREVIOUS/activate`. PREVIOUS is the
#            store path /nix/var/nix/profiles/system resolved to when this script started.
# Commands see PREVIOUS in their environment.
#
# When the guest answers again (by itself or after the restore), the command in AFTER_UP, if set,
# is run with `sh -c`, every 10 s until it succeeds, at most AFTER_UP_TRIES times (default 12);
# each exit status is logged. /run/current-system/sw/bin is on PATH, so it can run `belmont`.
#
# It detaches from the terminal and session (setsid) and logs to
# ~/Library/Logs/hypervisor-fallback-<name>.log, unless FOREGROUND=1. LOG, PROFILE, WAIT_STOP,
# LIMIT (seconds, default <minutes> * 60), POLL, WATCHDOG, SETTLE and BACK override the paths and
# times. bash 3.2, macOS tools only.
set -eu
PATH=/run/current-system/sw/bin:$PATH
export PATH

if [ $# -ne 2 ] && [ $# -ne 5 ]; then
  echo "usage: fallback.sh <guest name> <minutes> [<answers command> <stop command> <restore command>]" >&2
  exit 2
fi
name=$1
minutes=$2
LOG=${LOG:-$HOME/Library/Logs/hypervisor-fallback-$name.log}
PROFILE=${PROFILE:-/nix/var/nix/profiles/system}
WAIT_STOP=${WAIT_STOP:-600}
LIMIT=${LIMIT:-$((minutes * 60))}
POLL=${POLL:-5}
WATCHDOG=${WATCHDOG:-20}
SETTLE=${SETTLE:-5}
BACK=${BACK:-300}

# The generation the Mac runs now, resolved once: the apply makes a newer one.
if [ -z "${PREVIOUS:-}" ]; then
  PREVIOUS=$(/usr/bin/perl -MCwd -e 'print Cwd::realpath($ARGV[0])' "$PROFILE")
fi
export PREVIOUS

# The address in macOS's DHCP leases for the guest's MAC, which the lease file writes with each
# byte's leading zero dropped.
address() {
  local digest mac
  digest=$(printf %s "$name" | /usr/bin/shasum -a 256 | cut -c1-10)
  mac=$(echo "02$digest" | sed -e 's/../&:/g' -e 's/:$//' -e 's/^0//' -e 's/:0/:/g')
  /usr/bin/awk -v hw="hw_address=1,$mac" \
    '/ip_address=/ { sub(/.*=/, ""); ip = $0 } $1 == hw { print ip; exit }' /var/db/dhcpd_leases
}

if [ $# -eq 5 ]; then
  answers=$3
  stop=$4
  restore=$5
else
  if [ -z "${LABEL:-}" ]; then
    echo "fallback.sh: \`LABEL\` is required for the default stop command" >&2
    exit 2
  fi
  answers="/sbin/ping -c 1 -t 2 $(address)"
  stop="launchctl bootout gui/$(id -u)/$LABEL"
  # shellcheck disable=SC2016 # sh expands PREVIOUS when it runs the command
  restore='sudo -n "$PREVIOUS/sw/bin/nix-env" --profile /nix/var/nix/profiles/system --set "$PREVIOUS" && sudo -n "$PREVIOUS/activate"'
fi

# Re-runs this script in a new session with its output in the log, and returns to the caller.
if [ "${FOREGROUND:-}" != 1 ] && [ "${DETACHED:-}" != 1 ]; then
  mkdir -p "$(dirname "$LOG")"
  echo "previous generation: $PREVIOUS"
  echo "log: $LOG"
  DETACHED=1 PREVIOUS=$PREVIOUS /usr/bin/perl -MPOSIX -e 'setsid(); exec @ARGV' \
    /bin/bash "$0" "$@" </dev/null >>"$LOG" 2>&1 &
  echo "pid: $!"
  exit 0
fi

log() {
  local line
  line="$(date '+%Y-%m-%dT%H:%M:%S') $*"
  if [ "${FOREGROUND:-}" = 1 ]; then
    echo "$line"
    echo "$line" >>"$LOG"
  else
    echo "$line"
  fi
}

# Whether the answers command succeeds within WATCHDOG seconds; a command still running then is
# sent SIGTERM by its PID.
answer() {
  local pid deadline
  sh -c "$answers" </dev/null >/dev/null 2>&1 &
  pid=$!
  deadline=$(($(date +%s) + WATCHDOG))
  while kill -0 "$pid" 2>/dev/null; do
    if [ "$(date +%s)" -ge "$deadline" ]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      return 1
    fi
    sleep 1
  done
  wait "$pid"
}

# Polls the answers command every POLL seconds for at most `seconds`; prints the seconds it took.
poll() {
  local start
  start=$(date +%s)
  while [ $(($(date +%s) - start)) -lt "$1" ]; do
    if answer; then
      echo $(($(date +%s) - start))
      return 0
    fi
    sleep "$POLL"
  done
  return 1
}

# Runs the AFTER_UP command until it succeeds, at most AFTER_UP_TRIES times.
after_up() {
  local try status
  [ -n "${AFTER_UP:-}" ] || return 0
  try=1
  while [ "$try" -le "${AFTER_UP_TRIES:-12}" ]; do
    status=0
    (cd /tmp && sh -c "$AFTER_UP") </dev/null || status=$?
    log "after-up command exited $status (try $try)"
    [ "$status" -ne 0 ] || return 0
    try=$((try + 1))
    sleep 10
  done
}

log "watching \`$name\` (pid $$): answers \`$answers\`, stop \`$stop\`, restore \`$restore\`, previous generation $PREVIOUS, limit $LIMIT s"

start=$(date +%s)
while answer; do
  if [ $(($(date +%s) - start)) -ge "$WAIT_STOP" ]; then
    log "guest still answers after $WAIT_STOP s"
    break
  fi
  sleep "$POLL"
done
log "guest stopped answering after $(($(date +%s) - start)) s"

if seconds=$(poll "$LIMIT"); then
  log "guest answers after $seconds s"
  after_up
  exit 0
fi

log "guest did not answer within $LIMIT s; running the stop command"
status=0
sh -c "$stop" </dev/null || status=$?
log "stop command exited $status"
sleep "$SETTLE"
log "running the restore command"
status=0
sh -c "$restore" </dev/null || status=$?
log "restore command exited $status"
if seconds=$(poll "$BACK"); then
  log "guest came back after $seconds s"
  after_up
else
  log "guest did not come back within $BACK s"
fi
exit 1
