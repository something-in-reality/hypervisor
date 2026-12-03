# The guest's Mesa: the drivers the hypervisor's virtio-gpu device can use (Venus, zink on it,
# and the software rasterizers), with the loader naming zink for a device that offers Venus
# alone, so OpenGL reaches the GPU without an override, and zink uploading textures on Venus
# through staging buffers, which the Mac's GPU copies from.
{
  lib,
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
  (old: {
    patches = old.patches ++ [
      ./mesa-loader-venus-zink.patch
      ./mesa-zink-venus-staging-upload.patch
      ./mesa-wsi-prime-linear-pitch.patch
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
