#!/bin/bash
# requirement: R1.7
# needs: A
# threshold: hypervisor console shows login: and a root login works
# checkpoint: C1
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# shellcheck disable=SC2016 # the guest's shell expands the marker
output=$({
  sleep 2
  printf '\n'
  sleep 2
  printf 'root\n'
  sleep 3
  printf '\n'
  sleep 2
  printf 'echo $((6 * 7))-console\n'
  sleep 2
  printf 'exit\n'
} | "$HV" console "$CFG" 2>&1)
printf '%s\n' "$output"
prompt=no
if echo "$output" | grep -q 'login:'; then prompt=yes; fi
shell=no
if echo "$output" | grep -q '42-console'; then shell=yes; fi
measured "login prompt $prompt, root shell $shell"
[ "$prompt" = yes ] && [ "$shell" = yes ]
