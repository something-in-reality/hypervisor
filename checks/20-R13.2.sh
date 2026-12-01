#!/bin/bash
# requirement: R13.2
# needs: A
# threshold: SHA-256 of 2 GiB in the guest at most 1.15 times the Mac time
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

mac=$(elapsed sh -c 'head -c 2147483648 /dev/zero | /usr/bin/openssl dgst -sha256')
# shellcheck disable=SC2016 # the guest's shell expands it
milliseconds=$(guest 'start=$(date +%s%N); head -c 2147483648 /dev/zero | openssl dgst -sha256 >/dev/null; echo $((($(date +%s%N) - start) / 1000000))')
seconds=$(calc "$milliseconds / 1000")
ratio=$(calc "$seconds / $mac")
measured "guest $seconds s, Mac $mac s, ratio $ratio"
[ "$(calc "$ratio <= 1.15")" = 1 ]
