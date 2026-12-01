#!/bin/bash
# requirement: R9.5
# needs: A
# threshold: a `[[usb]]` added to the running guest's file is a USB disk in `lsblk` within 5 s and removing it detaches it within 5 s, with the boot ID unchanged; with it attached, stop saves the machine and the next start restores it
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

image=$RUN/usb.img
mkfile -n 64m "$image"
usb() {
  guest lsblk -dn -o NAME,SIZE,TRAN | awk '$3 == "usb" { print $1, $2 }'
}
attached() {
  [ -n "$(usb)" ]
}
detached() {
  [ -z "$(usb)" ]
}
detached
id=$(boot_id)
printf '\n[[usb]]\nimage = "%s"\n' "$image" >>"$CFG"
added=$(elapsed wait_for 10 attached)
disk=$(usb)
stop
saved=no
if [ -e "$DIR/machine.vzsave" ]; then saved=yes; fi
start
restored=no
if [ "$(boot_id)" = "$id" ]; then restored=yes; fi
wait_for 10 attached || true
after=$(usb)
write_config
removed=$(elapsed wait_for 10 detached)
same=no
if [ "$(boot_id)" = "$id" ]; then same=yes; fi
measured "attached $disk after $added s; saved $saved; restored $restored, then $after; detached after $removed s; same boot $same"
[ "$disk" = "sda 64M" ] && [ "$(calc "$added <= 5")" = 1 ] && [ "$(calc "$removed <= 5")" = 1 ] \
  && [ "$saved" = yes ] && [ "$restored" = yes ] && [ "$same" = yes ]
