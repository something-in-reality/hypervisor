# guest.sh <action> [argument…]: gputest's hands in the test guest, run as root over ssh with
# this file on standard input. Its files are in /tmp/gputest, which gputest fills first.
#
#   ready                    the session is up
#   failed                   the units of the system and of the session that failed
#   clear                    no windows, the output at scale 1 and powered on
#   firefox                  Firefox on the pattern page, in a profile of its own
#   work <name> [still] [software]
#                            the workload <name> full screen: Firefox in kiosk mode on
#                            $D/pages/<name>.html, or foot, printing numbers for `terminal` and
#                            showing what is typed for `typed`;
#                            <page>-script is the page scrolled by its own script, <page>-wheel the
#                            page left to the wheel (`#wheel`), each still as the page's still; with
#                            `software` Firefox draws with WebRender's software renderer and
#                            llvmpipe's GL, and presents shared memory; returns once it animates
#                            (a page's 60th frame, a terminal's window), or with `still` once it
#                            shows its still picture
#   disk                     fio's JSON on the disk: 1 GiB written and synced, 1 GiB read past the page
#                            cache, and 4 KiB written and synced again and again for 5 s
#   width <pixels>           the pattern's page that wide, windowed
#   fullscreen               the pattern's page as large as the display
#   title                    the focused window's title, once it has been the same for 0.6 s
#   upload [software]        the GL upload test, on llvmpipe with `software`
#   scenes                   the scenes on the device and on llvmpipe, into $D/scenes/{device,llvmpipe};
#                            the two renderer lines
#   deqp <suite>             deqp-runner's suite <suite>.toml, two at a time (the Mac's GPU is
#                            also its screen's); its unexpected results
#   msg <argument…>          `niri msg <argument…>`
#   pid                      niri's process id, 0 when it does not run
#   restart                  niri ended and started again by greetd, as a log out and in; its pid
#   foot <title>             a foot window titled <title> on the focused output
#   log                      niri's last lines in the journal
#
# GPUTEST_ENV, `VAR=value` words, is the environment of every program the actions start.
set -eu
D=/tmp/gputest
user() { runuser -u scratch -- env XDG_RUNTIME_DIR=/run/user/1000 "$@"; }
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
# GPU (on the CPU with $1 `true`), no rounded corners over the page.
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
    gfx.webrender.software "${1:-false}" \
    widget.gtk.rounded-bottom-corners.enabled false >$D/ff/user.js
  chown scratch $D/ff/user.js
  [ "${1:-false}" = true ] || touch $D/ff/device
}
case $1 in
  ready) ls /run/user/1000/niri.*.sock >/dev/null 2>&1 ;;
  failed)
    systemctl --failed --plain --no-legend
    user systemctl --user --failed --plain --no-legend ;;
  clear)
    closeall
    output=$(niri -j outputs | grep -o '"name":"[^"]*"' | head -1 | cut -d'"' -f4)
    niri action power-on-monitors
    niri output "$output" scale 1 ;;
  firefox)
    closeall
    profile
    niri action spawn -- env ${GPUTEST_ENV:-} firefox --new-instance --profile $D/ff "file://$D/pattern.html"
    await pattern ;;
  work)
    closeall
    still=${3:-}; [ "$still" = still ] || still=
    software=; [ "${3:-}" = software ] || [ "${4:-}" = software ] && software=true
    case $2 in
      typed)
        niri action spawn -- env ${GPUTEST_ENV:-} foot --fullscreen --font=monospace:size=13 --title=typed cat
        await typed ;;
      terminal)
        # Animating, it prints numbers without end. Still, 60 rows of ten numbers without a cursor,
        # then the title `still`, under them one cell whose background turns between two colours
        # a channel apart for 5 s, so the display keeps receiving frames, then rests.
        if [ -n "$still" ]; then
          awk 'BEGIN { for (i = 1; i <= 60; i++) { s = ""; for (j = 0; j < 10; j++) s = s sprintf("%08d ", (i * 7919 + j * 104729) % 100000000); print s } }' >$D/terminal.txt
          command="printf '\\033[?25l\\033[H'; cat $D/terminal.txt; printf '\\033]2;still\\007'; i=0; while [ \$i -lt 100 ]; do printf '\\033[62;1H\\033[48;2;%d;128;128m \\033[0m' \$((128 + i % 2)); sleep 0.05; i=\$((i + 1)); done; sleep 1000"
        else
          command="seq 1 1000000000"
        fi
        niri action spawn -- env ${GPUTEST_ENV:-} foot --fullscreen --font=monospace:size=13 sh -c "$command"
        n=0; until [ -n "$(windows)" ]; do sleep 0.2; n=$((n + 1)); [ $n -le 150 ] || { echo "no foot window"; exit 1; }; done
        [ -z "$still" ] || await still ;;
      *)
        page=${2%-script}; page=${page%-wheel}
        case $2 in *-wheel) mode=wheel ;; *) mode= ;; esac
        [ -z "$still" ] || mode=still
        # llvmpipe's buffers on this device are dma-bufs niri can scan out but the device cannot
        # show, so the reference presents through WebRender's software renderer in shared memory.
        # The still on the device follows the animation on the device: it starts from that
        # profile, which Firefox has filled, in half the time.
        [ -n "$still" ] && [ -z "$software" ] && [ -e $D/ff/device ] || profile $software
        niri action spawn -- env ${GPUTEST_ENV:-} ${software:+LIBGL_ALWAYS_SOFTWARE=1} firefox --new-instance --profile $D/ff --kiosk "file://$D/pages/$page.html${mode:+#$mode}"
        if [ -n "$still" ]; then await still; else await animating; fi ;;
    esac ;;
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
  upload) env ${GPUTEST_ENV:-} ${2:+LIBGL_ALWAYS_SOFTWARE=1} gputest-upload ;;
  scenes)
    rm -rf $D/scenes
    for driver in device llvmpipe; do
      mkdir -p $D/scenes/$driver
      software=; [ $driver = llvmpipe ] && software=LIBGL_ALWAYS_SOFTWARE=1
      env ${GPUTEST_ENV:-} $software gputest-scenes $D/scenes/$driver >$D/scenes/$driver.log 2>&1 || { cat $D/scenes/$driver.log; exit 1; }
      grep '^renderer: ' $D/scenes/$driver.log
    done ;;
  deqp)
    rm -rf $D/deqp
    env ${GPUTEST_ENV:-} deqp-runner suite --suite "$D/$2.toml" --output $D/deqp --jobs 2 >$D/deqp.log 2>&1 || true
    grep -E '^(Pass|Fail|Crash|Skip|Flake|Warn|Missing|ExpectedFail|UnexpectedPass|UnexpectedImprovement|Timeout)[a-zA-Z()]*:' $D/deqp.log | tail -1
    cat $D/deqp/failures.csv 2>/dev/null || { tail -n 5 $D/deqp.log; exit 1; } ;;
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
