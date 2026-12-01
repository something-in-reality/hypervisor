#!/bin/bash
# requirement: R2.1
# needs: A
# threshold: the designated requirement names local.hypervisor and the certificate, not a cdhash
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

requirement=$(codesign -d -r- "$HV" 2>&1 | grep '^designated' || true)
measured "$requirement"
echo "$requirement" | grep -qF 'identifier "local.hypervisor"' &&
  echo "$requirement" | grep -qE 'certificate (root|leaf)' &&
  ! echo "$requirement" | grep -q cdhash
