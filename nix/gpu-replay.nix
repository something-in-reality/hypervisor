# `gpu-replay [capture]`: replays a gfxreconstruct capture of a guest client's Vulkan calls on the
# Mac's KosmicKrisp, with no guest, and prints per frame the wall time, the render passes and
# their GPU time, then the passes by colour target: the benchmark of the driver alone.
#
# The replayed frames are black: the replay has the page's passes, draws and submits and none of
# its fragment work, so its times are the driver's cost of passes and submits, not the page's
# cost on the GPU.
#
# The capture defaults to ./gpu-replay/heavy.gfxr.zst: frames 150 to 189 of Firefox's zink on
# gputest's heavy page, a page of backdrop filters, shadows, gradients and 2D canvases, taken in
# the test guest with the gfxreconstruct layer (`GFXRECON_CAPTURE_FRAMES=150-189`), whose
# `ProcessImportFdForImage` returns at once: the layer reads back each image bound to imported
# memory, and Firefox, which binds its canvases' dma-bufs every frame, crashes in that read. A
# capture is kept when every semaphore its frames wait on is signalled or imported in them: the
# layer's state holds no import made before the first frame. Where the client polled a
# submission and found it done, the replay waits for it, so a frame's wall time holds a wait for
# each such poll; its GPU time does not. The driver is ./kosmickrisp.nix with
# ./gpu-replay/pass-time.patch, which adds the timer; `VK_DRIVER_FILES` names another build of
# it. `RUNS` is the number of untimed replays (default 2), which one timed replay follows.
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
