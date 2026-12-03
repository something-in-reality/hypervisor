# `gpu-check`: programs run on the Mac's KosmicKrisp with no guest, each of which exits 0 when
# what it checks is right.
#
# ./gpu-check/unroll.c: flat shading with last-vertex provoking from one index range, across a
# write to the index buffer and a change of vertex offset: the driver's unrolled index ranges.
#
# `devices-test`, the `devices` crate's tests: a Venus context in the render server, and the
# fences of a worker that is killed.
#
# `VK_DRIVER_FILES` names another build of the driver.
{
  callPackage,
  devices-test,
  glslang,
  lib,
  stdenv,
  vulkan-headers,
  vulkan-loader,
  writeShellApplication,
}:
let
  kosmickrisp = callPackage ./kosmickrisp.nix { };

  checks = stdenv.mkDerivation {
    name = "gpu-check-programs";
    src = ./gpu-check;
    nativeBuildInputs = [ glslang ];
    buildInputs = [
      vulkan-headers
      vulkan-loader
    ];
    buildPhase = ''
      glslangValidator -V --vn flat_vert -o flat_vert.h flat.vert
      glslangValidator -V --vn flat_frag -o flat_frag.h flat.frag
      $CC -std=c11 -O1 -Wall -Werror -I. unroll.c -lvulkan -o unroll
    '';
    installPhase = ''
      install -D -t $out/bin unroll
    '';
  };
in
writeShellApplication {
  name = "gpu-check";
  runtimeEnv.GPU_CHECK_DRIVER = "${kosmickrisp}/share/vulkan/icd.d/kosmickrisp_mesa_icd.aarch64.json";
  text = ''
    export VK_DRIVER_FILES=''${VK_DRIVER_FILES:-$GPU_CHECK_DRIVER}
    ${lib.getExe' checks "unroll"}
    venus=$(${lib.getExe devices-test} venus 2>&1) || { echo "$venus"; exit 1; }
    echo "a dead worker's fences retire: pass"
  '';
}
