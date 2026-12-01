#!/bin/bash
# requirement: R13.5
# needs: A
# threshold: the guest has /dev/kvm (nested virtualization is on wherever the Mac supports it)
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

kvm=no
if guest test -c /dev/kvm; then kvm=yes; fi
mode=$(guest "dmesg | grep -i -m1 -E 'kvm.*(initialized|mode)' || true")
measured "/dev/kvm $kvm; $mode"
[ "$kvm" = yes ]
