#!/bin/bash
# requirement: R8.4
# needs: A
# threshold: run from an installed app, replacing the app as belmont's activation does (hypervisor-install: copy to Hypervisor.app.new, rm -rf the app, rename) and renaming in a configuration with a hardware change leaves the guest running with the same boot ID for 30 s; SIGTERM then powers it off cleanly within 55 s (journal ends with "Reached target System Power Off", next boot's fsck clean, nothing forced), and the next start runs the new app
# checkpoint: C4
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

source_app=$(cd "$(dirname "$HV")/../.." && pwd)
apps=$RUN/Applications
app=$apps/Hypervisor.app
tested=$HV
trap 'HV=$tested; restart_default' EXIT

# The guest under the installed app.
stop
mkdir -p "$apps"
cp -R "$source_app" "$app"
HV=$app/Contents/MacOS/hypervisor
start
id=$(boot_id)
old=$(stat -f %i "$HV")
forced=$(grep -c 'FORCED STOP' "$RUN/hypervisor.log" || true)

# belmont's activation: the configuration replaced in one rename, then hypervisor-install's
# steps (its signing is the copy's own here).
{ cat "$CFG"; echo 'nested_virtualization = true'; } >"$CFG.new"
mv -f "$CFG.new" "$CFG"
rm -rf "$app.new"
cp -R "$source_app" "$app.new"
chmod -R u+w "$app.new"
rm -rf "$app"
mv "$app.new" "$app"
sleep 30
alive=no
if running && [ "$(boot_id)" = "$id" ]; then alive=yes; fi

seconds=$(elapsed stop) || seconds="failed $seconds"
start
new=$(stat -f %i "$HV")
runs_new=no
if [ "$(lsof -t "$HV" 2>/dev/null | head -n 1)" = "$(cat "$RUN/pid")" ] && [ "$new" != "$old" ]; then runs_new=yes; fi
clean=$(shutdown_evidence)
forced=$(($(grep -c 'FORCED STOP' "$RUN/hypervisor.log" || true) - forced))
measured "running after the replace $alive; stop $seconds s, $clean, forced $forced; next start runs the new app $runs_new"
[ "$alive" = yes ] && [ "$(calc "$seconds <= 55")" = 1 ] && [ "$clean" = "poweroff yes fsck clean" ] &&
  [ "$forced" = 0 ] && [ "$runs_new" = yes ]
