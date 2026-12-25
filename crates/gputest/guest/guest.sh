# guest.sh <action> [argument…]: gputest's hands in the test guest, run as root over ssh with
# this file on standard input. Its files are in /tmp/gputest, which gputest fills first.
#
#   ready                    the session is up
#   failed                   the units of the system and of the session that failed
#   opengl                   what OpenGL programs get, by eglinfo
#   clear                    no windows, the output at scale 1 and powered on
#   firefox                  Firefox on the pattern page, in a profile of its own
#   scroll                   Firefox full screen on a long text page of its own
#   typed                    a terminal full screen that shows what is typed
#   disk                     fio's JSON on the disk: 1 GiB written and synced, 1 GiB read past the page
#                            cache, and 4 KiB written and synced again and again for 5 s
#   width <pixels>           the pattern's page that wide, windowed
#   fullscreen               the pattern's page as large as the display
#   title                    the focused window's title, once it has been the same for 0.6 s
#   deqp <suite>             deqp-runner's suite <suite>.toml, two at a time (the Mac's GPU is
#                            also its screen's); its unexpected results
#   benchmark <program> [option…]
#                            glmark2-es2-wayland or vkmark in a window; its output
#   motionmark [seconds]     MotionMark in Firefox full screen, each test that long (30 s by default);
#                            the text of its results
#   copy <kind>              a new text, picture or file (and a folder) on the clipboard; what it is
#   paste <kind>             what the clipboard holds of that kind
#   attack <path>            what the Mac gives a hostile guest that asks for the Mac's file <path>
#   msg <argument…>          `niri msg <argument…>`
#   pid                      niri's process id, 0 when it does not run
#   restart                  niri ended and started again by greetd, as a log out and in; its pid
#   foot <title>             a foot window titled <title> on the focused output
#   log                      niri's last lines in the journal
set -eu
D=/tmp/gputest
user() { runuser -u scratch -- env XDG_RUNTIME_DIR=/run/user/1000 "$@"; }
# A program of the user's in niri's session.
window() { user env WAYLAND_DISPLAY="$(basename /run/user/1000/wayland-?)" "$@"; }
pid() { user systemctl --user show -p MainPID --value niri.service; }
niri() { user env NIRI_SOCKET="$(ls /run/user/1000/niri.*."$(pid)".sock)" niri msg "$@"; }
title() { niri focused-window 2>/dev/null | sed -n 's/^ *Title: "\(.*\)"$/\1/p'; }
windows() { niri -j windows | grep -o '"id":[0-9]*' | cut -d: -f2; }
# Waits up to 30 s for the focused window's title to begin with $1.
await() {
  n=0
  until title | grep -q "^$1"; do sleep 0.2; n=$((n + 1)); [ $n -le 150 ] || { echo "no window titled $1, the focused one is \"$(title)\""; exit 1; }; done
}
# Closes every window and waits up to 5 s for them, and for a Firefox on gputest's profile, which
# writes the profile until it exits, to end.
closeall() {
  for id in $(windows); do niri action close-window --id "$id"; done
  pkill -f -- "--profile $D/ff" || true
  n=0
  while { [ -n "$(windows)" ] || pgrep -f -- "--profile $D/ff" >/dev/null; } && [ $n -lt 50 ]; do sleep 0.1; n=$((n + 1)); done
}
# A new Firefox profile: no first-run pages, no colour management of the canvas, WebRender on the
# GPU, no rounded corners over the page.
profile() {
  rm -rf $D/ff && mkdir -p $D/ff && chown scratch $D/ff
  printf 'user_pref("%s", %s);\n' \
    browser.aboutwelcome.enabled false \
    browser.startup.homepage_override.mstone '"ignore"' \
    browser.shell.checkDefaultBrowser false \
    browser.sessionstore.resume_from_crash false \
    datareporting.policy.dataSubmissionEnabled false \
    toolkit.telemetry.reportingpolicy.firstRun false \
    gfx.color_management.mode 0 \
    gfx.webrender.all true \
    widget.gtk.rounded-bottom-corners.enabled false >$D/ff/user.js
  chown scratch $D/ff/user.js
}
hash() { sha256sum | cut -d' ' -f1; }
case $1 in
  ready) ls /run/user/1000/niri.*.sock >/dev/null 2>&1 ;;
  failed)
    systemctl --failed --plain --no-legend
    user systemctl --user --failed --plain --no-legend ;;
  opengl) eglinfo -B -p gbm ;;
  clear)
    closeall
    output=$(niri -j outputs | grep -o '"name":"[^"]*"' | head -1 | cut -d'"' -f4)
    niri action power-on-monitors
    niri output "$output" scale 1 ;;
  firefox)
    closeall
    profile
    niri action spawn -- firefox --new-instance --profile $D/ff "file://$D/pattern.html"
    await pattern ;;
  scroll)
    closeall
    profile
    niri action spawn -- firefox --new-instance --profile $D/ff --kiosk about:license
    await Licenses ;;
  typed)
    closeall
    niri action spawn -- foot --fullscreen --font=monospace:size=13 --title=typed cat
    await typed ;;
  disk)
    fio --output-format=json --directory=/var/tmp --filename=fio --size=1g --bs=1m --ioengine=psync \
      --name=write --rw=write --end_fsync=1 \
      --name=read --stonewall --rw=read --direct=1 \
      --name=sync --stonewall --rw=randwrite --bs=4k --fsync=1 --time_based --runtime=5
    rm /var/tmp/fio ;;
  width)
    niri action set-column-width "$2"
    await "pattern $2x" ;;
  fullscreen)
    niri action fullscreen-window
    await "pattern $(niri outputs | sed -n 's/^ *Current mode: \([0-9x]*\) .*/\1/p')" ;;
  title)
    last=; same=0
    while [ $same -lt 3 ]; do now=$(title); [ "$now" = "$last" ] && same=$((same + 1)) || same=0; last=$now; sleep 0.2; done
    echo "$last" ;;
  deqp)
    rm -rf $D/deqp
    deqp-runner suite --suite "$D/$2.toml" --output $D/deqp --jobs 2 >$D/deqp.log 2>&1 || true
    grep -E '^(Pass|Fail|Crash|Skip|Flake|Warn|Missing|ExpectedFail|UnexpectedPass|UnexpectedImprovement|Timeout)[a-zA-Z()]*:' $D/deqp.log | tail -1
    cat $D/deqp/failures.csv 2>/dev/null || { tail -n 5 $D/deqp.log; exit 1; } ;;
  benchmark)
    closeall
    shift
    window "$@" ;;
  motionmark)
    set -o pipefail
    closeall
    rm -rf $D/motionmark && mkdir -p $D/motionmark && chown scratch $D/motionmark
    darkhttpd /etc/gputest/MotionMark --addr 127.0.0.1 --port 8000 --daemon >/dev/null
    window geckodriver --profile-root $D/motionmark >$D/motionmark/log 2>&1 &
    session=
    trap 'curl -s -X DELETE "$driver$session" >/dev/null; pkill geckodriver; pkill darkhttpd' EXIT
    driver=http://127.0.0.1:4444/session
    post() { curl -sS --fail-with-body --json "$2" "$driver$session$1"; }
    script() { post /execute/sync "$(jq -n --arg script "$1" '{script: $script, args: []}')" | jq -r .value; }
    # Asks the page $1 once a second, for 10 min at most, until it answers true; a failed question ends the action.
    until_true() {
      n=0
      while answer=$(script "$1"); [ "$answer" != true ]; do sleep 1; n=$((n + 1)); [ $n -le 600 ] || { echo "MotionMark did not end"; exit 1; }; done
    }
    curl -s --retry 50 --retry-connrefused --retry-delay 1 http://127.0.0.1:4444/status >/dev/null
    session=/$(post "" '{"capabilities": {"alwaysMatch": {"moz:firefoxOptions": {"args": ["--kiosk"]}}}}' | jq -r .value.sessionId)
    post /url '{"url": "http://127.0.0.1:8000/developer.html"}' >/dev/null
    # The form's first box is the suite that the score is of.
    script 'document.querySelector("#suites label input").click()' >/dev/null
    until_true 'return !document.getElementById("start-button").disabled'
    script "${2:+document.getElementById(\"test-interval\").value = $2;} document.getElementById(\"start-button\").click()" >/dev/null
    until_true 'return document.getElementById("results").classList.contains("selected")'
    script 'return document.getElementById("results").innerText' ;;
  copy)
    mkdir -p $D/clip
    head -c 300000 /dev/urandom >"$D/clip/a file"
    chmod -R a+rX $D/clip
    case $2 in
      text) echo "from the guest, ü $(hash <"$D/clip/a file")" | tee $D/clip/text | window wl-copy --trim-newline >/dev/null 2>&1; cat $D/clip/text ;;
      picture) window wl-copy --type image/png <"$D/clip/a file" >/dev/null 2>&1; hash <"$D/clip/a file" ;;
      file)
        printf 'file://%s\r\n' "$D/clip/a%20file" $D/clip | window wl-copy --type text/uri-list >/dev/null 2>&1
        echo "a file $(hash <"$D/clip/a file")" ;;
    esac ;;
  paste)
    case $2 in
      text) window wl-paste --no-newline ;;
      picture) window wl-paste --type image/png | hash ;;
      file)
        window wl-paste --no-newline --type text/uri-list | tr -d '\r' | while read -r url; do
          file=$(printf '%s' "${url#file://}" | sed 's/%20/ /g')
          echo "$(basename "$file") $(hash <"$file")"
        done ;;
    esac 2>&1 || true ;;
  attack)
    drop=/run/user/1000/systemd/user/hypervisor-session@.service.d
    rm -f $D/attack.log
    user mkdir -p $drop
    printf '[Service]\nExecStart=\nExecStart=%s %s %s\n' "$(command -v bash)" $D/attack.sh "$2" >$drop/attack.conf
    chmod a+rwx $D
    agent() { user systemctl --user daemon-reload; user systemctl --user stop 'hypervisor-session@*.service'; }
    agent
    n=0; until grep -q '^end$' $D/attack.log 2>/dev/null || [ $n -gt 100 ]; do sleep 0.2; n=$((n + 1)); done
    rm $drop/attack.conf
    agent
    cat $D/attack.log ;;
  msg) shift; niri "$@" ;;
  pid) pid ;;
  restart)
    old=$(pid)
    user systemctl --user stop niri.service
    n=0
    until new=$(pid) && [ "$new" != 0 ] && [ "$new" != "$old" ] && ls /run/user/1000/niri.*."$new".sock >/dev/null 2>&1; do
      sleep 0.2; n=$((n + 1)); [ $n -le 150 ] || { echo "niri did not start again in 30 s: $(journalctl _SYSTEMD_USER_UNIT=niri.service -n 5 -o cat --no-pager)"; exit 1; }
    done
    echo "$new" ;;
  foot)
    niri action spawn -- foot --title="$2" sleep 1000
    n=0; until niri -j windows | grep -q "\"title\":\"$2\""; do sleep 0.2; n=$((n + 1)); [ $n -le 150 ] || { echo "no window titled $2"; exit 1; }; done ;;
  log) journalctl _SYSTEMD_USER_UNIT=niri.service -n 15 -o cat --no-pager ;;
esac
