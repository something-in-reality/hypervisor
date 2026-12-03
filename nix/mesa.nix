# The guest's Mesa: the drivers the hypervisor's virtio-gpu device can use (Venus, zink on it,
# and the software rasterizers), with the loader naming zink for a device that offers Venus
# alone, so OpenGL reaches the GPU without an override, zink uploading textures on Venus
# through staging buffers, which the Mac's GPU copies from, and Venus answering an image's DRM
# format modifier and plane layouts from its cache of image requirements, without a wait for the
# renderer.
{
  lib,
  callPackage,
  fetchFromGitLab,
  mesa,
}:
(mesa.override {
  galliumDrivers = [
    "llvmpipe"
    "zink"
  ];
  vulkanDrivers = [
    "swrast"
    "virtio"
  ];
  vulkanLayers = [ "device-select" ];
}).overrideAttrs
  (old: rec {
    # 26.3 is the first release whose zink tracks render passes on KosmicKrisp.
    version = "26.3.1";
    src = fetchFromGitLab {
      domain = "gitlab.freedesktop.org";
      owner = "mesa";
      repo = "mesa";
      rev = "mesa-${version}";
      hash = "sha256-wOftyyAhQT/gtCZrmVPnqkSPvUKJlSExTe0++5MZj44=";
    };
    # Venus's protocol headers, which Mesa takes as a Meson subproject from this release on.
    postPatch = old.postPatch + ''
      cp -r ${callPackage ./venus-protocol.nix { }} subprojects/venus-protocol-1.1.3
      chmod -R u+w subprojects/venus-protocol-1.1.3
    '';
    patches = old.patches ++ [
      ./mesa-loader-venus-zink.patch
      ./mesa-zink-venus-staging-upload.patch
      ./mesa-wsi-wayland-explicit-modifiers.patch
      ./mesa-venus-image-layout-cache.patch
    ];
    # The cross tools are the Asahi and Panfrost compilers, whose drivers this build leaves out.
    mesonFlags = lib.filter (flag: !(lib.hasPrefix "-Dtools=" flag)) old.mesonFlags ++ [
      # VA-API has no driver among these.
      (lib.mesonEnable "gallium-va" false)
    ];
    # spirv2dxil belongs to Dozen, also left out.
    postInstall = old.postInstall + ''
      mkdir -p $spirv2dxil
    '';
  })
