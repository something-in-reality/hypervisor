capture=${1:-$GPU_REPLAY_CAPTURE}
export VK_DRIVER_FILES=${VK_DRIVER_FILES:-$GPU_REPLAY_DRIVER}

# The frames' wall time is the fastest untimed run's: the Mac's other load only adds to a run's,
# and so does the timer. One more run, timed, gives the passes and the GPU time of the commits,
# which the driver reports each second and at its exit, on standard error.
out=$(mktemp) timed=$(mktemp) err=$(mktemp)
trap 'rm -f "$out" "$timed" "$err"' EXIT
replay() { gfxrecon-replay --swapchain offscreen --remove-unsupported "$capture"; }
for run in $(seq "${RUNS:-2}"); do
  replay >>"$out" 2>/dev/null || echo "replay $run: exit $?" >&2
done
KK_PASS_TIME=1 replay >"$timed" 2>"$err" || echo "timed replay: exit $?" >&2

# One line on stdout, then the classes of passes on stderr. The driver's `KKGPU` lines have the
# GPU time of the commits; its `KKPASS` lines have each class of passes as
# `<width>x<height>/<load action>[/same] n<passes> <ms>;`, `/same` where the pass before had the
# same target; a pass's time runs from the end of the pass before it, in whichever commit.
awk -v timed="$timed" '
  match($0, /[0-9.]+ seconds, [0-9]+ frames, [0-9]+ loop/) {
    split(substr($0, RSTART), f, " ")
    if (FILENAME == timed) timed_frames += f[3]
    else { frames += f[3]; if (!wall || f[1] / f[3] < wall) wall = f[1] / f[3] }
  }
  match($0, /KKGPU pid [0-9]+ [0-9]+ commits, GPU [0-9.]+ ms/) {
    split(substr($0, RSTART), g, " ")
    gpu += g[7]
  }
  match($0, /KKPASS pid [0-9]+ passes .*/) {
    n = split(substr($0, RSTART), w, " ")
    for (i = 10; i + 2 <= n; i += 3) {
      class_ms[w[i]] += w[i + 2]; class_passes[w[i]] += substr(w[i + 1], 2)
      passes += substr(w[i + 1], 2)
    }
  }
  END {
    if (!frames || !timed_frames || !passes) { print "no frames or no pass times in the replay output" > "/dev/stderr"; exit 1 }
    printf "%d frames: %.0f passes, GPU %.1f ms a frame; wall %.1f ms a frame\n",
      frames, passes / timed_frames, gpu / timed_frames, wall * 1000
    for (k in class_passes)
      printf "%8.2f ms %5.0f passes  %s\n", class_ms[k] / timed_frames,
        class_passes[k] / timed_frames, k | "sort -k1,1 -rn | head -n 12 >&2"
  }' "$out" "$timed" "$err"
