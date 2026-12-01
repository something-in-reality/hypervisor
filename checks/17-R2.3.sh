#!/bin/bash
# requirement: R2.3
# needs: A
# threshold: only com.apple.security.virtualization; no hardened runtime
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

keys=$(codesign -d --entitlements - --xml "$HV" 2>/dev/null | grep -o '<key>[^<]*</key>' | sed 's/<[^>]*>//g' | tr '\n' ' ' || true)
flags=$(codesign -d -v "$HV" 2>&1 | sed -n 's/^CodeDirectory .*flags=\([^ ]*\).*/\1/p')
measured "entitlements $keys; flags $flags"
[ "$keys" = "com.apple.security.virtualization " ] && case $flags in *runtime*) false ;; esac
