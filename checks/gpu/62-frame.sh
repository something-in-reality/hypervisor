#!/bin/bash
# requirement: R4.4
# needs: A
# threshold: amber renders a 1920x1080 gradient offscreen through Venus and writes it as a PNG, copied to the Mac as RUN/frame.png
# checkpoint: C2
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

guest "rm -f /tmp/frame.png; amber -d -i /tmp/frame.png /etc/gpu/triangle.amber"
guest "cat /tmp/frame.png" >"$RUN/frame.png"
dimensions=$(sips -g pixelWidth -g pixelHeight "$RUN/frame.png" | awk '/pixel/ { print $2 }' | paste -sd x -)
measured "$RUN/frame.png $(wc -c <"$RUN/frame.png" | tr -d ' ') bytes, $dimensions"
[ "$dimensions" = 1920x1080 ]
