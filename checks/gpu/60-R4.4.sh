#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: in the guest, vulkaninfo --summary names a Venus device on the Apple GPU
# checkpoint: C2
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

summary=$(guest vulkaninfo --summary 2>&1)
echo "$summary"
names=$(echo "$summary" | sed -n 's/^[[:space:]]*deviceName[[:space:]]*= //p' | paste -sd ';' -)
measured "$names"
case "$names" in *Venus*Apple*) ;; *) exit 1 ;; esac
