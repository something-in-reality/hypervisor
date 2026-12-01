#!/bin/bash
# requirement: R11.3
# needs: A
# threshold: `plan` shows a new `[[forward]]` as live; written to the running guest's file, `curl` through it reaches the guest's vsock responder within 2 s; removed, its port refuses within 10 s (a tick that mounts the home or waits for the agent delays it); the boot ID is unchanged
# checkpoint: C10
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

port=47080
url=http://127.0.0.1:$port/
listens() {
  nc -z 127.0.0.1 "$port" 2>/dev/null
}
answers() {
  [ "$(curl -s --max-time 2 "$url")" = scratch ]
}
refuses() {
  ! curl -s --max-time 1 -o /dev/null "$url"
}
# The guest has settled: since its last start the agent answered and the home is mounted, so no
# tick waits on either.
settled() {
  tail -n +"$(grep -n ' runs: ' "$RUN/hypervisor.log" | tail -1 | cut -d: -f1)" "$RUN/hypervisor.log" \
    | grep -q "mounted the guest's home"
}
wait_for 60 settled
refuses
id=$(boot_id)
candidate=$RUN/candidate.toml
cp "$CFG" "$candidate"
printf '\n[[forward]]\nguest = 8080\nlisten = "127.0.0.1:%s"\n' "$port" >>"$candidate"
plan=$(hv plan "$candidate")
mv "$candidate" "$CFG"
listening=$(elapsed wait_for 10 listens)
added=$(calc "$listening + $(elapsed wait_for 10 answers)")
write_config
removed=$(elapsed wait_for 10 refuses)
same=no
if [ "$(boot_id)" = "$id" ]; then same=yes; fi
measured "plan: $plan; listening after $listening s, answered after $added s; refused after $removed s; same boot $same"
[ "$plan" = "forward none -> 127.0.0.1:$port=vsock:8080 live" ] && [ "$same" = yes ] \
  && [ "$(calc "$added <= 2")" = 1 ] && [ "$(calc "$removed <= 10")" = 1 ]
