#!/bin/bash
# requirement: R8.2
# needs: A
# threshold: at 3 GiB, plan of a candidate changing memory to 2 GiB, home and sound prints exactly live, live, at restart
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap restart_default EXIT
stop
configure memory '"3GiB"'
start

candidate=$RUN/candidate.toml
cp "$CFG" "$candidate"
CFG=$candidate configure memory '"2GiB"'
CFG=$candidate configure home false
CFG=$candidate configure sound '{ output = true }'
plan=$("$HV" plan "$candidate")
printf '%s\n' "$plan"
measured "$(echo "$plan" | tr '\n' ';')"
[ "$(echo "$plan" | wc -l)" -eq 3 ] &&
  echo "$plan" | grep -q '^memory .* live$' &&
  echo "$plan" | grep -q '^home .* live$' &&
  echo "$plan" | grep -q '^sound .* at restart$'
