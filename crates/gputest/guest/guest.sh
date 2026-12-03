# guest.sh <action> [argument…]: gputest's hands in the test guest, run as root over ssh with
# this file on standard input. Its files are in /tmp/gputest, which gputest fills first.
#
#   ready                    the session is up
#   clear                    no windows, the output at scale 1 and powered on
#   firefox                  Firefox on the pattern page, in a profile of its own
#   width <pixels>           the focused column that wide, windowed
#   fullscreen               the focused window full screen
#   title                    the focused window's title, once it has been the same for 0.6 s
#   upload [software]        the GL upload test, on llvmpipe with `software`
#   scenes                   the scenes on the device and on llvmpipe, into $D/scenes/{device,llvmpipe};
#                            the two renderer lines
#   deqp <suite>             deqp-runner's suite <suite>.toml, two at a time (the Mac's GPU is
#                            also its screen's); its unexpected results
#
# GPUTEST_ENV, `VAR=value` words, is the environment of every program the actions start.
set -eu
D=/tmp/gputest
niri() { runuser -u scratch -- env NIRI_SOCKET="$(ls /run/user/1000/niri.*.sock | head -1)" niri msg "$@"; }
title() { niri focused-window 2>/dev/null | sed -n 's/^ *Title: "\(.*\)"$/\1/p'; }
case $1 in
  ready) ls /run/user/1000/niri.*.sock >/dev/null 2>&1 ;;
  clear)
    for id in $(niri -j windows | grep -o '"id":[0-9]*' | cut -d: -f2); do niri action close-window --id "$id"; done
    output=$(niri -j outputs | grep -o '"name":"[^"]*"' | head -1 | cut -d'"' -f4)
    niri action power-on-monitors
    niri output "$output" scale 1
    n=0; while [ -n "$(niri -j windows | grep -o '"id":[0-9]*')" ] && [ $n -lt 50 ]; do sleep 0.1; n=$((n + 1)); done ;;
  firefox)
    # A Firefox of an earlier run on this profile ends first: it writes the profile until it exits.
    pkill -f -- "--profile $D/ff" || true
    n=0; while pgrep -f -- "--profile $D/ff" >/dev/null && [ $n -lt 50 ]; do sleep 0.1; n=$((n + 1)); done
    rm -rf $D/ff && mkdir -p $D/ff && chown scratch $D/ff
    # No first-run pages, no colour management of the canvas, WebRender on the GPU.
    cat > $D/ff/user.js <<'EOF'
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("gfx.color_management.mode", 0);
user_pref("gfx.webrender.all", true);
user_pref("gfx.webrender.software", false);
user_pref("widget.gtk.rounded-bottom-corners.enabled", false);
EOF
    chown scratch $D/ff/user.js
    niri action spawn -- env ${GPUTEST_ENV:-} firefox --new-instance --profile $D/ff "file://$D/pattern.html"
    n=0; until title | grep -q '^pattern'; do sleep 0.2; n=$((n + 1)); [ $n -le 150 ] || { echo "no Firefox window"; exit 1; }; done ;;
  width) niri action set-column-width "$2" ;;
  fullscreen) niri action fullscreen-window ;;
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
      head -1 $D/scenes/$driver.log
    done ;;
  deqp)
    rm -rf $D/deqp
    env ${GPUTEST_ENV:-} deqp-runner suite --suite "$D/$2.toml" --output $D/deqp --jobs 2 >$D/deqp.log 2>&1 || true
    grep -E '^(Pass|Fail|Crash|Skip|Flake|Warn|Missing|ExpectedFail|UnexpectedPass|UnexpectedImprovement|Timeout)[a-zA-Z()]*:' $D/deqp.log | tail -1
    cat $D/deqp/failures.csv 2>/dev/null || { tail -n 5 $D/deqp.log; exit 1; } ;;
esac
