#!/bin/bash
# requirement: R7.2
# needs: A
# threshold: a PNG set on the Mac is `image/png` in the guest with the same bytes and dimensions, and a PNG copied in the guest is on the Mac with the same bytes and dimensions
# checkpoint: C7
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# The width and height in a PNG's header, read from standard input.
dimensions() {
  od -An -tu1 -j16 -N8 | awk 'NR == 1 { printf "%dx%d", $1 * 16777216 + $2 * 65536 + $3 * 256 + $4, $5 * 16777216 + $6 * 65536 + $7 * 256 + $8 }'
}

# Whether the guest's selection offers a PNG image.
offers_png() {
  session 'wl-paste -l' | grep -qx image/png
}

# Whether the Mac's pasteboard holds the guest's image.
has_guest_png() {
  pasteboard get-png "$RUN/back.png" 2>/dev/null && [ "$(shasum -a 256 <"$RUN/back.png" | cut -d' ' -f1)" = "$sent_sum" ]
}

login_session
clipboard_ready

# A 3×2 red image from the Mac, a 4×5 blue one from the guest.
base64 -d >"$RUN/mac.png" <<<'iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAIAAAASFvFNAAAAEElEQVR4nGP4z8AAQQxwFgBB0gX7h/C5SAAAAABJRU5ErkJggg=='
base64 -d >"$RUN/guest.png" <<<'iVBORw0KGgoAAAANSUhEUgAAAAQAAAAFCAIAAADtz9qMAAAAEElEQVR4nGNgYPiPhEjnAABz6RPtfGwjrQAAAABJRU5ErkJggg=='

pasteboard set-png "$RUN/mac.png"
wait_for 5 offers_png || { measured "the guest offers no image/png: $(session "wl-paste -l" | tr "\n" " ")"; exit 1; }
types=$(session 'wl-paste -l' | tr '\n' ' ')
in_guest=$(session 'wl-paste -t image/png | sha256sum' | cut -d' ' -f1)
guest_size=$(session 'wl-paste -t image/png' | dimensions)
mac_sum=$(shasum -a 256 <"$RUN/mac.png" | cut -d' ' -f1)
mac_size=$(dimensions <"$RUN/mac.png")

sent_sum=$(shasum -a 256 <"$RUN/guest.png" | cut -d' ' -f1)
guest "cat >/tmp/guest.png" <"$RUN/guest.png"
session "wl-copy -t image/png </tmp/guest.png >/dev/null 2>&1"
wait_for 5 has_guest_png || { measured "the guest's image did not reach the Mac"; exit 1; }
back_sum=$(shasum -a 256 <"$RUN/back.png" | cut -d' ' -f1)
back_size=$(dimensions <"$RUN/back.png")

measured "guest types: ${types}; Mac to guest $mac_size -> $guest_size, same bytes: $([ "$in_guest" = "$mac_sum" ] && echo yes || echo no); guest to Mac 4x5 -> $back_size, same bytes: $([ "$back_sum" = "$sent_sum" ] && echo yes || echo no)"
[ "$in_guest" = "$mac_sum" ] && [ "$guest_size" = "$mac_size" ] && [ "$back_sum" = "$sent_sum" ] && [ "$back_size" = 4x5 ]
