#!/bin/bash
# requirement: R11.1
# needs: A
# threshold: curl -sI https://cache.nixos.org in the guest answers 200
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

code=$(guest "curl -sI -o /dev/null -w '%{http_code}' https://cache.nixos.org" || true)
measured "HTTP $code"
[ "$code" = 200 ]
