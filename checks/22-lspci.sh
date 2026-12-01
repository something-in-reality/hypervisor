#!/bin/bash
# requirement: C1 devices
# needs: A
# threshold: lspci -n lists 1af4 devices 1041, 1042, 1043, 1044 and 1053
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

ids=$(guest lspci -n | awk '{ print $3 }' | sed -n 's/^1af4://p' | sort -u | tr '\n' ' ')
measured "1af4: $ids"
for id in 1041 1042 1043 1044 1053; do
  case " $ids" in *" $id "*) ;; *) exit 1 ;; esac
done
