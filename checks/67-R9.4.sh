#!/bin/bash
# requirement: R9.4
# needs: A
# threshold: lsblk -d -o ROTA,SCHED shows 0 none for the guest's disk
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

shown=$(guest 'lsblk -dn -o NAME,ROTA,SCHED -e 7,11')
measured "$shown"
[ "$(echo "$shown" | awk '{ print $2, $3 }')" = "0 none" ]
