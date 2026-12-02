#!/bin/bash
# The scratch guest's lifecycle and the helpers every check sources. hypervisor-test sets HV, CFG,
# DIR (the guest's directory), RUN (the run directory), HV_HOME (the HOME every hypervisor command
# runs with, so scratch guests register and mount there and never beside the owner's guests),
# NAME, GUEST (an ssh command), IMAGE and REPO.
# macOS tools only, bash 3.2.

set -eEuo pipefail
trap 'echo "failed: $BASH_COMMAND (line $LINENO)" >&2' ERR

# Scratch guests' notifications are logged, never shown: the permission prompt is the owner's.
export HYPERVISOR_TEST_NO_NOTIFICATIONS=1

# Prints `measured: <value>`, the line hypervisor-test reports.
measured() {
  echo "measured: $*"
}

# Runs `command…` until it succeeds, for at most `seconds`.
wait_for() {
  local deadline=$(($(date +%s) + $1))
  shift
  until "$@"; do
    [ "$(date +%s)" -lt "$deadline" ] || return 1
    sleep 0.1
  done
}

# Prints the wall-clock seconds `command…` took, to the millisecond; its standard output is
# discarded and its standard error goes to the log.
elapsed() {
  local TIMEFORMAT=%3R
  { time "$@" >/dev/null 2>&3; } 3>&2 2>&1
}

# Prints the value of an awk expression: `calc "$a < 0.1"` prints 1 or 0.
calc() {
  awk "BEGIN { print ($1) }"
}

# Runs the hypervisor under test with HOME set to HV_HOME.
hv() {
  HOME=$HV_HOME "$HV" "$@"
}

# Runs a command in the guest as root over vsock ssh.
guest() {
  # shellcheck disable=SC2086 # GUEST is an ssh command line
  $GUEST "$@"
}

boot_id() {
  guest cat /proc/sys/kernel/random/boot_id
}

# Prints the Mac's free memory in percent, from memory_pressure.
free_memory() {
  /usr/bin/memory_pressure | sed -n 's/^System-wide memory free percentage: \([0-9]*\)%$/\1/p'
}

# Writes the default configuration of the guest NAME in DIR to CFG; its home is mounted at
# HV_HOME/NAME.
write_config() {
  cat >"$CFG" <<EOF
name = "$NAME"
directory = "$DIR"
memory = "2GiB"
disk_size = "8GiB"
home = true
EOF
}

# Sets `key = value` in CFG, in place; `value` is TOML.
configure() {
  local text
  if grep -q "^$1 = " "$CFG"; then
    text=$(sed "s|^$1 = .*|$1 = $2|" "$CFG")
  else
    text=$(printf '%s\n%s = %s' "$(cat "$CFG")" "$1" "$2")
  fi
  printf '%s\n' "$text" >"$CFG"
}

# Creates the guest: DIR with `disk.raw` an APFS clone of IMAGE, and the default configuration.
create() {
  mkdir -p "$DIR"
  cp -c "$IMAGE" "$DIR/disk.raw"
  write_config
}

# Whether the hypervisor named by RUN/pid runs.
running() {
  [ -s "$RUN/pid" ] && kill -0 "$(cat "$RUN/pid")" 2>/dev/null
}

# Starts `hv run $CFG` in the background (pid in RUN/pid, its exit status in RUN/status when it
# exits) and waits up to 120 s for ssh. Refused below 25% free memory.
start() {
  local free deadline
  free=$(free_memory)
  if [ -z "$free" ] || [ "$free" -lt 25 ]; then
    echo "start: free memory ${free}% is below 25%" >&2
    return 1
  fi
  cat >"$RUN/ssh_config" <<EOF
Host scratch
  User root
  ProxyCommand /usr/bin/env HOME=$HV_HOME $HV connect $CFG
  StrictHostKeyChecking no
  UserKnownHostsFile /dev/null
  ControlMaster no
  ControlPath none
  LogLevel ERROR
  PreferredAuthentications none,password
  BatchMode no
  Ciphers aes128-gcm@openssh.com
  ServerAliveInterval 2
  ServerAliveCountMax 2
  ConnectTimeout 10
EOF
  rm -f "$RUN/pid" "$RUN/status"
  # A separate sh waits for the hypervisor and records its status; being an exec'd program, it
  # holds none of this shell's descriptors, so `$(elapsed start)` returns.
  # shellcheck disable=SC2016 # sh expands its own arguments
  HOME=$HV_HOME /bin/sh -c '"$0" run "$1" & echo $! >"$2/pid"; wait $!; echo $? >"$2/status"' \
    "$HV" "$CFG" "$RUN" </dev/null >>"$RUN/hypervisor.log" 2>&1 &
  wait_for 5 test -s "$RUN/pid"
  deadline=$(($(date +%s) + 120))
  until guest true 2>/dev/null; do
    if [ -e "$RUN/status" ]; then
      echo "start: $HV exited with status $(cat "$RUN/status"), see $RUN/hypervisor.log" >&2
      return 1
    fi
    if [ "$(date +%s)" -ge "$deadline" ]; then
      echo "start: no ssh within 120 s" >&2
      return 1
    fi
    sleep 0.1
  done
}

# Sends SIGTERM to the hypervisor RUN/pid names, waits up to 150 s for it to exit and returns its
# exit status.
stop() {
  local pid
  [ -s "$RUN/pid" ] || return 0
  pid=$(cat "$RUN/pid")
  kill -TERM "$pid" 2>/dev/null || true
  if ! wait_for 150 exited "$pid"; then
    echo "stop: $HV ($pid) still runs after 150 s" >&2
    return 1
  fi
  rm -f "$RUN/pid"
  wait_for 5 test -s "$RUN/status"
  return "$(cat "$RUN/status")"
}

exited() {
  ! kill -0 "$1" 2>/dev/null
}

# Prints the free -b total of the guest's memory, in bytes.
memory_total() {
  guest free -b | awk '/^Mem:/ { print $2 }'
}

# Prints the Mac's memory pressure level: 1 normal, 2 warning, 4 critical.
pressure() {
  sysctl -n kern.memorystatus_vm_pressure_level
}

# Writes the default configuration and restarts the guest with it.
restart_default() {
  write_config
  stop
  start
}

# Prints the guest's balloon size in MiB, from the `Balloon:` line of /proc/meminfo.
balloon() {
  guest "awk '/^Balloon:/ { print int(\$2 / 1024) }' /proc/meminfo"
}

# Prints the pid of the Virtualization.framework VM process (com.apple.Virtualization.VirtualMachine,
# an XPC service of the hypervisor) that holds DIR/disk.raw open.
vm_process() {
  local pid
  for pid in $(lsof -t "$DIR/disk.raw"); do
    case $(ps -o comm= -p "$pid") in
      *com.apple.Virtualization.VirtualMachine) echo "$pid" && return 0 ;;
    esac
  done
  echo "vm_process: no VM process holds $DIR/disk.raw" >&2
  return 1
}

# Prints the physical footprint of process `pid` in MiB, from top's MEM column (`123M`, `2G`).
phys_footprint() {
  top -l 1 -pid "$1" -stats mem | tail -1 | awk '{
    v = $1
    sub(/[+-]$/, "", v)
    unit = substr(v, length(v))
    n = v + 0
    if (unit == "K") n /= 1024
    else if (unit == "G") n *= 1024
    else if (unit == "B") n /= 1048576
    print int(n)
  }'
}

# The named pasteboard the hypervisor uses in place of the general one when run by the harness, so a
# check never reads or replaces the owner's clipboard and AppKit never asks to allow a paste.
export HYPERVISOR_TEST_PASTEBOARD=${HYPERVISOR_TEST_PASTEBOARD:-hypervisor-test-$(basename "$RUN")}

# Runs checks/pasteboard.js on the test pasteboard; the `set-…` commands print nothing.
pasteboard() {
  local script
  script=$(dirname "${BASH_SOURCE[0]}")/pasteboard.js
  case $1 in
    set-*) osascript -l JavaScript "$script" "$HYPERVISOR_TEST_PASTEBOARD" "$@" >/dev/null ;;
    *) osascript -l JavaScript "$script" "$HYPERVISOR_TEST_PASTEBOARD" "$@" ;;
  esac
}

# Fails unless this runs in the login session, where the pasteboard is: a launchd agent in
# gui/<uid>, not an ssh or belmont session.
login_session() {
  local manager
  manager=$(launchctl managername)
  [ "$manager" = Aqua ] || {
    measured "needs the login session (launchctl managername: $manager)"
    return 1
  }
}

# Runs a shell command line in the guest as `scratch`, in its home and its headless Wayland
# session.
session() {
  guest "cd /home/scratch && runuser -u scratch -- env HOME=/home/scratch XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-1 sh -c $(printf %q "$1")"
}

# Waits up to 60 s for the clipboard to carry text from the Mac to the guest's session.
clipboard_ready() {
  local deadline=$(($(date +%s) + 60)) text
  text="ready $RANDOM"
  pasteboard set-text "$text"
  until [ "$(session 'wl-paste -n 2>/dev/null')" = "$text" ]; do
    [ "$(date +%s)" -lt "$deadline" ] || return 1
    sleep 0.5
  done
}

# Prints the Mac's clock in milliseconds.
milliseconds() {
  perl -MTime::HiRes=time -e 'printf "%d\n", time * 1000'
}

# After a stop and a start: prints `poweroff yes|no fsck clean|<line>`, whether the previous boot's
# journal ends with the power-off target and what this boot's fsck of the root said.
shutdown_evidence() {
  local off fsck
  off=$(guest "journalctl -b -1 -o cat | tail -n 20 | grep -q 'Reached target System Power Off' && echo yes || echo no")
  fsck=$(guest "journalctl -b 0 -o cat | grep -E '^root: ' | head -n 1")
  case $fsck in
    *': clean, '*) fsck=clean ;;
    '') fsck=none ;;
  esac
  echo "poweroff $off fsck $fsck"
}
