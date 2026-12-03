capture=${1:-$GPU_REPLAY_CAPTURE}
export VK_DRIVER_FILES=${VK_DRIVER_FILES:-$GPU_REPLAY_DRIVER}
export KK_PASS_TIME=1

# The replay tool's lines and the driver's are kept apart: written to one file, the driver's line
# at exit lands inside the replay tool's last.
out=$(mktemp) err=$(mktemp)
trap 'rm -f "$out" "$err"' EXIT
for run in $(seq "${RUNS:-8}"); do
  gfxrecon-replay --swapchain offscreen --remove-unsupported "$capture" >>"$out" 2>>"$err" ||
    echo "replay $run: exit $?" >&2
done

# One line on stdout, then the classes of passes on stderr. The replay tool reports its frames
# and their time, of which the line has the fastest run's: the Mac's other load only adds to a
# run's. The driver reports at its exit the passes of the process: each
# class as `<width>x<height>/<load action>[/same] n<passes> <ms in>+<ms before>;`, `/same` where
# the pass before had the same target.
awk '
  match($0, /[0-9.]+ seconds, [0-9]+ frames, [0-9]+ loop/) {
    split(substr($0, RSTART), f, " "); frames += f[3]
    if (!wall || f[1] / f[3] < wall) wall = f[1] / f[3]
  }
  match($0, /KKPASS pid [0-9]+ in passes .*/) {
    n = split(substr($0, RSTART), w, " ")
    inside += w[6]; before += w[10]
    for (i = 15; i + 2 <= n; i += 3) {
      split(w[i + 2], t, /[+;]/)
      class_in[w[i]] += t[1]; class_before[w[i]] += t[2]; class_passes[w[i]] += substr(w[i + 1], 2)
      passes += substr(w[i + 1], 2)
    }
  }
  END {
    if (!frames || !passes) { print "no frames or no pass times in the replay output" > "/dev/stderr"; exit 1 }
    printf "%d frames: %.0f passes, GPU %.1f ms in passes + %.1f ms before passes, a frame; wall %.1f ms a frame\n",
      frames, passes / frames, inside / frames, before / frames, wall * 1000
    for (k in class_passes)
      printf "%8.2f + %-8.2f %5.0f passes  %s\n", class_in[k] / frames, class_before[k] / frames,
        class_passes[k] / frames, k | "sort -k3,3 -rn | head -n 12 >&2"
  }' "$out" "$err"
