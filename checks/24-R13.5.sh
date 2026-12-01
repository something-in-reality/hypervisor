#!/bin/bash
# requirement: R13.5
# needs: A
# threshold: with nested_virtualization = true the guest has /dev/kvm, and stop shuts the guest down instead of saving (a new boot ID after stop and start)
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

stop
configure nested_virtualization true
start
kvm=no
if guest test -c /dev/kvm; then kvm=yes; fi
mode=$(guest "dmesg | grep -i -m1 -E 'kvm.*(initialized|mode)' || true")
id=$(boot_id)
stop
saved=no
if [ -e "$DIR/machine.vzsave" ]; then saved=yes; fi
start
booted=no
if [ "$(boot_id)" != "$id" ]; then booted=yes; fi
restart_default
measured "/dev/kvm $kvm; $mode; stop saved $saved; next start booted $booted"
[ "$kvm" = yes ] && [ "$saved" = no ] && [ "$booted" = yes ]
