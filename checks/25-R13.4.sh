#!/bin/bash
# requirement: R13.4
# needs: A
# threshold: without `rosetta` the guest module's unit is skipped; with `rosetta = true` an x86_64-linux `hello` prints `Hello, world!`, also after a stop and a start from saved state (same boot ID)
# checkpoint: C11
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

without=$(guest systemctl is-active hypervisor-rosetta || true)
stop
configure rosetta true
start
unit=$(guest systemctl is-active hypervisor-rosetta || true)
machine=$(guest 'od -An -tx1 -j18 -N2 "$(readlink -f "$(command -v hello)")"' | tr -d ' ')
out=$(guest hello 2>&1 || true)
id=$(boot_id)
stop
saved=no
if [ -e "$DIR/machine.vzsave" ]; then saved=yes; fi
start
restored=no
if [ "$(boot_id)" = "$id" ]; then restored=yes; fi
again=$(guest hello 2>&1 || true)
restart_default
measured "without: unit $without; with: unit $unit, e_machine $machine, hello: $out; saved $saved; restored $restored; after restore: $again"
[ "$without" = inactive ] && [ "$machine" = 3e00 ] && [ "$out" = "Hello, world!" ] \
  && [ "$saved" = yes ] && [ "$restored" = yes ] && [ "$again" = "Hello, world!" ]
