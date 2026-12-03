# `gpu-replay [capture]`: replays a gfxreconstruct capture of a guest client's Vulkan calls on the
# Mac's KosmicKrisp, with no guest, and prints per frame the wall time, the render passes and
# their GPU time, then the passes by colour target: the benchmark of the driver alone.
#
# The capture defaults to ./gpu-replay/heavy.gfxr.zst: four frames of Firefox's zink on a page of
# backdrop filters, shadows and gradients, taken in the guest with the gfxreconstruct layer. The
# driver is ./kosmickrisp.nix with ./gpu-replay/pass-time.patch, which adds the timer;
# `VK_DRIVER_FILES` names another build of it. `RUNS` is the number of untimed replays (default
# 8), which one timed replay follows.
{
  lib,
  callPackage,
  gawk,
  gfxreconstruct,
  lz4,
  python3,
  runCommand,
  vulkan-loader,
  writeShellApplication,
  zlib,
  zstd,
}:
let
  kosmickrisp = (callPackage ./kosmickrisp.nix { }).overrideAttrs (old: {
    patches = old.patches ++ [ ./gpu-replay/pass-time.patch ];
  });

  # nixpkgs' package without its X11 and Wayland inputs, which the replay tool does not need on
  # macOS.
  replay = gfxreconstruct.overrideAttrs (old: {
    buildInputs = [
      lz4
      python3
      zlib
      zstd
    ];
    postInstall = ''
      wrapProgram $out/bin/gfxrecon-replay \
        --prefix DYLD_LIBRARY_PATH : ${lib.makeLibraryPath [ vulkan-loader ]}
      rm -r $out/lib/{cmake,pkgconfig}
    '';
    meta = old.meta // {
      platforms = lib.platforms.darwin;
    };
  });

  heavy = runCommand "heavy.gfxr" { nativeBuildInputs = [ zstd ]; } ''
    zstd -d ${./gpu-replay/heavy.gfxr.zst} -o $out
  '';
in
writeShellApplication {
  name = "gpu-replay";
  runtimeInputs = [
    gawk
    replay
  ];
  runtimeEnv = {
    GPU_REPLAY_CAPTURE = heavy;
    GPU_REPLAY_DRIVER = "${kosmickrisp}/share/vulkan/icd.d/kosmickrisp_mesa_icd.aarch64.json";
  };
  text = builtins.readFile ./gpu-replay/gpu-replay.sh;
}
