#!/bin/bash
# requirement: R2.1
# needs: A
# threshold: the designated requirement names the bundle's own identifier and the certificate, not a cdhash
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

identifier=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$(dirname "$HV")/../Info.plist")
requirement=$(codesign -d -r- "$HV" 2>&1 | grep '^designated' || true)
measured "bundle $identifier; $requirement"
echo "$requirement" | grep -qF "identifier \"$identifier\"" &&
  echo "$requirement" | grep -qE 'certificate (root|leaf)' &&
  ! echo "$requirement" | grep -q cdhash
