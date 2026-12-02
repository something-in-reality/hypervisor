# The guest's Mesa: the drivers a virtio-gpu device can use (virgl, zink on Venus, and the
# software rasterizers), with the loader naming zink for a device that offers Venus alone, so
# OpenGL reaches the GPU under either renderer without an override, zink flushing in one
# batch, which Venus carries to the Mac as one submission and one fence, and zink uploading
# textures on Venus through staging buffers, which the Mac's GPU copies from.
{
  lib,
  mesa,
}:
(mesa.override {
  galliumDrivers = [
    "llvmpipe"
    "virgl"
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
      ./mesa-zink-one-batch.patch
      ./mesa-zink-venus-staging-upload.patch
    ];
    # The cross tools are the Asahi and Panfrost compilers, whose drivers this build leaves out.
    mesonFlags = lib.filter (flag: !(lib.hasPrefix "-Dtools=" flag)) old.mesonFlags;
    # spirv2dxil belongs to Dozen, also left out.
    postInstall = old.postInstall + ''
      mkdir -p $spirv2dxil
    '';
  })
