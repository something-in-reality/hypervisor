# KosmicKrisp, Mesa's Vulkan driver on Metal, alone: Mesa main with the patches in
# ./kosmickrisp applied in name order. They give the driver what the guest's zink needs for
# desktop OpenGL 4.6 and OpenGL ES 3.2 and to composite on dma-bufs: linear colour attachments,
# transform feedback and the rest each patch describes.
#
#   nix build --impure --expr 'with (builtins.getFlake "github:nixos/nixpkgs/<pin>").legacyPackages.aarch64-darwin; callPackage ./nix/kosmickrisp.nix { }'
{
  lib,
  fetchFromGitLab,
  llvmPackages,
  mesa,
}:
let
  patchDir = ./kosmickrisp;
  patches = map (name: patchDir + "/${name}") (
    lib.sort lib.lessThan (
      lib.attrNames (lib.filterAttrs (name: _: lib.hasSuffix ".patch" name) (builtins.readDir patchDir))
    )
  );

  driverOnly = mesa.override {
    eglPlatforms = [ ];
    galliumDrivers = [ ];
    vulkanDrivers = [ "kosmickrisp" ];
    vulkanLayers = [ ];
  };
in
driverOnly.overrideAttrs (old: {
  pname = "kosmickrisp";
  version = "27.0.0-unstable-2026-12-02";

  src = fetchFromGitLab {
    domain = "gitlab.freedesktop.org";
    owner = "mesa";
    repo = "mesa";
    rev = "41265af8487cf13218596c6bee6fde59a5d8c6d5";
    hash = "sha256-qTRI4tSBT1cwFK64WOUO4j1+vvQhJTKB62YX4/buZPY=";
  };

  inherit patches;

  # libclang is found beside LLVM's libraries, which nixpkgs keeps apart.
  postPatch = (old.postPatch or "") + ''
    substituteInPlace meson.build --replace-fail \
      "llvm_libdir = dep_llvm.get_variable(cmake : 'LLVM_LIBRARY_DIR', configtool: 'libdir')" \
      "llvm_libdir = '${lib.getLib llvmPackages.libclang}/lib'"
  '';

  mesonFlags =
    lib.filter (
      flag:
      !(lib.hasPrefix "-Dclang-libdir" flag)
      && !(lib.hasPrefix "-Dglx" flag)
    ) old.mesonFlags
    ++ [
      (lib.mesonOption "glx" "disabled")
      (lib.mesonBool "opengl" false)
      (lib.mesonEnable "gles1" false)
      (lib.mesonEnable "gles2" false)
      (lib.mesonEnable "egl" false)
    ];

  outputs = [ "out" ];
  postFixup = "";
})
