#!/bin/bash
# requirement: measure: ssh
# needs: A
# threshold: none: reports ssh connect-and-run time over 10 connections
# checkpoint: M
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

times=$(for _ in 1 2 3 4 5 6 7 8 9 10; do elapsed guest true; done | sort -n)
measured "median $(echo "$times" | sed -n 5p) s, min $(echo "$times" | head -1) s, max $(echo "$times" | tail -1) s"
