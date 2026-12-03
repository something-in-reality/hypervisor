# The GPU test guest (`crates/gputest`): the scratch guest with a desktop, plus the guest's side of
# the checks: the GL upload test, dEQP-VK and deqp-runner. The checks' pages, suites and baselines
# are copied in by `gputest` at each run.
{ pkgs, ... }:
let
  # Texture uploads with pixel-store parameters, read back and compared, on surfaceless EGL.
  upload = pkgs.runCommandCC "gputest-upload" { buildInputs = [ pkgs.libGL ]; } ''
    mkdir -p $out/bin
    $CC -O2 -Wall -o $out/bin/gputest-upload ${../crates/gputest/guest/upload.c} -lEGL -lGLESv2
  '';
in
{
  imports = [ ./scratch-display.nix ];

  environment.systemPackages = [
    upload
    pkgs.vulkan-cts
    pkgs.deqp-runner
  ];
  # dEQP-VK's case lists, which suites name.
  environment.etc."gputest/vk-default".source = "${pkgs.vulkan-cts}/vk-default";
}
