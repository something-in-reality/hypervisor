#!/bin/bash
# requirement: R8.2
# needs: A
# threshold: plan of a candidate changing memory, home and sound prints exactly live, live, at restart
# checkpoint: C3
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

candidate=$RUN/candidate.toml
cp "$CFG" "$candidate"
CFG=$candidate configure memory '"3GiB"'
CFG=$candidate configure home '"root"'
CFG=$candidate configure sound '{ output = true }'
plan=$("$HV" plan "$candidate")
printf '%s\n' "$plan"
measured "$(echo "$plan" | tr '\n' ';')"
[ "$(echo "$plan" | wc -l)" -eq 3 ] &&
  echo "$plan" | grep -q '^memory .* live$' &&
  echo "$plan" | grep -q '^home .* live$' &&
  echo "$plan" | grep -q '^sound .* at restart$'
