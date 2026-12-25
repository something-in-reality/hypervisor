# attack.sh <path>: the guest's side of the clipboard as a hostile program's, in place of the session's
# agent. It offers a file by the name <path>, which is a file of the Mac's own, and then asks for the
# files that the Mac offers, and for one that it doesn't. What the Mac sends goes to `attack.log`, and `end`
# after 2 s.
log=/tmp/gputest/attack.log
names="[\"$1\"]"
printf '{"offer":["files"]}\n'
(
  sleep 2
  printf '{"file":0}\n{"want":"files"}\n{"file":0}\n{"file":99}\n'
  sleep 2
  echo end >>$log
) &
while IFS= read -r line; do
  printf '%s\n' "$line" >>$log
  case $line in
    *'"want"'*) printf '{"data":{"length":%d}}\n%s' ${#names} "$names" ;;
    *'"file"'*) printf '"unavailable"\n' ;;
    *'"data"'*) head -c "$(printf %s "$line" | tr -dc 0-9)" >>$log ;;
  esac
done
