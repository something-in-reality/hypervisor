#!/bin/bash
# requirement: R11.1
# needs: A
# threshold: curl -sI https://cache.nixos.org in the guest answers 200 within 30 s of ssh answering
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

answers() {
  code=$(guest "curl -sI -o /dev/null -w '%{http_code}' https://cache.nixos.org" || true)
  [ "$code" = 200 ]
}
wait_for 30 answers || true
measured "HTTP $code"
[ "$code" = 200 ]
