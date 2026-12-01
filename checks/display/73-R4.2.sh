#!/bin/bash
# requirement: R4.2
# needs: O
# threshold: press Control-Option-Command-Escape in the guest's window (it becomes an ordinary window), drag its corner: within a second niri's output follows (`niri msg outputs`)
# checkpoint: C5
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

echo "Press Control-Option-Command-Escape in the guest's window, then resize the window."
echo "Each resize is logged as 'gpu: display 0 WxH' in $RUN/hypervisor.log; niri's mode follows."
