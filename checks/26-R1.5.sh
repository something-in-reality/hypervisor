#!/bin/bash
# requirement: R1.5
# needs: A
# threshold: run three times as a launchd agent in the login session, the guest's home is mounted or its mount times out with a logged error each time, and SIGTERM is answered within 15 s each time
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

label=local.hypervisor-test.$(basename "$RUN")
target=gui/$(id -u)/$label
point=$(cd "$HV_HOME" && pwd -P)/$NAME

# Whether the launchd job has no running process.
job_stopped() {
  ! launchctl print "$target" 2>/dev/null | grep -q '^[[:space:]]*pid = '
}

# Whether no process has the guest's disk open.
disk_free() {
  ! lsof -t "$DIR/disk.raw" >/dev/null 2>&1
}

# Whether the launchd job is gone.
job_unloaded() {
  ! launchctl print "$target" >/dev/null 2>&1
}

# Whether the home is mounted, or the log reports that its mount timed out.
home_settled() {
  mount | grep -qF " on $point (" || grep -q 'timed out' "$RUN/launchd-$1.log"
}

stop
results=""
passed=yes
for i in 1 2 3; do
  cat >"$RUN/$label.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$label</string>
<key>ProgramArguments</key><array><string>$HV</string><string>run</string><string>$CFG</string></array>
<key>EnvironmentVariables</key><dict><key>HOME</key><string>$HV_HOME</string></dict>
<key>RunAtLoad</key><true/>
<key>StandardErrorPath</key><string>$RUN/launchd-$i.log</string>
</dict></plist>
EOF
  launchctl bootstrap "gui/$(id -u)" "$RUN/$label.plist"
  home=none
  if wait_for 120 guest true && wait_for 40 home_settled "$i"; then
    if mount | grep -qF " on $point ("; then home=mounted; else home="timed out"; fi
  fi
  start_ms=$(milliseconds)
  launchctl kill TERM "$target"
  if wait_for 15 job_stopped; then
    answered=$(($(milliseconds) - start_ms))
  else
    answered=none
  fi
  launchctl bootout "$target" 2>/dev/null || true
  wait_for 30 job_unloaded || true
  # The next run starts only once no process holds the disk: a label can be gone while the
  # framework's VM process of a stopped run still tears down.
  wait_for 60 disk_free || true
  results="$results run $i: home $home, stopped after ${answered} ms;"
  if [ "$home" = none ] || [ "$answered" = none ]; then passed=no; fi
done
rm -f "$RUN/$label.plist"
start
measured "$results"
[ "$passed" = yes ]
