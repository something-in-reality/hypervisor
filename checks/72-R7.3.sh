#!/bin/bash
# requirement: R7.3
# needs: A
# threshold: a file copied on the Mac is `text/uri-list` in the guest naming a file with the same SHA-256, at the same path under a share and copied to ~/Downloads/clipboard otherwise, and a file copied in the guest likewise on the Mac
# checkpoint: C7
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

# The path of the one file:// URI on standard input, decoded.
uri_path() {
  local uri
  uri=$(tr -d '\r' | head -1)
  uri=${uri#file://}
  printf '%b\n' "${uri//%/\\x}"
}

sha() {
  shasum -a 256 <"$1" | cut -d' ' -f1
}

# Whether the Mac's pasteboard names the guest's file.
has_guest_file() {
  pasteboard get-files | grep -q 'from the guest.bin$'
}

# Copies `path` on the Mac and prints the path the guest's uri-list names, then its SHA-256 there.
mac_to_guest() {
  pasteboard set-files "$1"
  sleep 0.5
  local path
  path=$(session 'wl-paste -n -t text/uri-list' | uri_path)
  echo "$path"
  guest "sha256sum $(printf %q "$path")" | cut -d' ' -f1
}

share=$RUN/share
stop
printf '\n[[share]]\npath = "%s"\n' "$share" >>"$CFG"
start
login_session
tag=$(printf %s "$share" | shasum -a 256 | cut -c1-36)
guest "mkdir -p $share && mount -t virtiofs $tag $share"
clipboard_ready

head -c 3000000 /dev/urandom >"$RUN/from the mac.bin"
out=$(mac_to_guest "$RUN/from the mac.bin")
copied=${out%$'\n'*} copied_sum=${out##*$'\n'}
head -c 1000000 /dev/urandom >"$share/shared.bin"
out=$(mac_to_guest "$share/shared.bin")
shared=${out%$'\n'*} shared_sum=${out##*$'\n'}

guest "head -c 2000000 /dev/urandom >'/home/scratch/from the guest.bin' && chown scratch '/home/scratch/from the guest.bin'"
in_guest=$(guest "sha256sum '/home/scratch/from the guest.bin'" | cut -d' ' -f1)
session "wl-copy -t text/uri-list 'file:///home/scratch/from%20the%20guest.bin' </dev/null >/dev/null 2>&1"
wait_for 10 has_guest_file || true
on_mac=$(pasteboard get-files)
on_mac_sum=$(sha "$on_mac" 2>/dev/null || true)
restart_default

measured "Mac file -> $copied (same bytes: $([ "$copied_sum" = "$(sha "$RUN/from the mac.bin")" ] && echo yes || echo no)); shared file -> $shared (same bytes: $([ "$shared_sum" = "$(sha "$share/shared.bin")" ] && echo yes || echo no)); guest file -> $on_mac (same bytes: $([ "$on_mac_sum" = "$in_guest" ] && echo yes || echo no))"
[ "$copied" = "/home/scratch/Downloads/clipboard/from the mac.bin" ] &&
  [ "$copied_sum" = "$(sha "$RUN/from the mac.bin")" ] &&
  [ "$shared" = "$share/shared.bin" ] &&
  [ "$shared_sum" = "$(sha "$share/shared.bin")" ] &&
  [ "$on_mac" = "$HV_HOME/Downloads/clipboard/from the guest.bin" ] &&
  [ "$on_mac_sum" = "$in_guest" ]
