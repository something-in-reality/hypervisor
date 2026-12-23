# The GPU test guest (`crates/gputest`): the scratch guest with a desktop, plus the guest's side of
# the checks: the GL upload test, the scenes, dEQP-VK, deqp-runner and fio. The checks' pages, suites
# and baselines are copied in by `gputest` at each run.
{ pkgs, ... }:
let
  # A program of `guest/<name>.c` on surfaceless EGL and GLES: `upload`, texture uploads with
  # pixel-store parameters read back and compared; `scenes`, still scenes read back to files.
  program =
    name:
    pkgs.runCommandCC "gputest-${name}" { buildInputs = [ pkgs.libGL ]; } ''
      mkdir -p $out/bin
      $CC -O2 -Wall -o $out/bin/gputest-${name} ${../crates/gputest/guest + "/${name}.c"} -lEGL -lGLESv2
    '';
in
{
  imports = [ ./scratch-display.nix ];

  environment.systemPackages = [
    (program "upload")
    (program "scenes")
    pkgs.vulkan-cts
    pkgs.deqp-runner
    pkgs.fio
  ];
  # dEQP-VK's case lists, which suites name.
  environment.etc."gputest/vk-default".source = "${pkgs.vulkan-cts}/vk-default";
}
