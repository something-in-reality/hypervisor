# The scratch guest with Mesa's Venus driver, for the GPU spike: the scratch configuration plus
# the virtio-gpu driver, Vulkan and headless Vulkan workloads (`vkmark --winsys headless`, and
# `amber -i <file>.png`, which renders offscreen and writes the frame).
{ pkgs, ... }:
{
  imports = [ ./scratch.nix ];

  # Linux 7.2 and later align blobs to the device's `blob_alignment`: the Mac's 16 KiB pages.
  boot.kernelPackages = pkgs.linuxPackages_latest;
  boot.initrd.availableKernelModules = [ "virtio_gpu" ];
  hardware.graphics.enable = true;

  environment.systemPackages = with pkgs; [
    vulkan-tools
    vkmark
    # GCC 15's array-bounds warning in its bundled SPIRV-Tools stops the build otherwise.
    (google-amber.overrideAttrs (old: {
      env = (old.env or { }) // {
        NIX_CFLAGS_COMPILE = "-Wno-error=array-bounds";
      };
    }))
    drm_info
    # modetest: page flips of dumb buffers on the scanout, with the rate it reaches.
    libdrm.bin
  ];

  # A triangle rendered offscreen at 1920×1080; `amber -i frame.png triangle.amber` writes it.
  environment.etc."gpu/triangle.amber".text = ''
    #!amber
    SHADER vertex vert PASSTHROUGH
    SHADER fragment frag GLSL
    #version 430
    layout(location = 0) out vec4 color;
    void main() { color = vec4(gl_FragCoord.x / 1920.0, gl_FragCoord.y / 1080.0, 0.5, 1.0); }
    END
    BUFFER framebuffer FORMAT B8G8R8A8_UNORM
    PIPELINE graphics pipeline
      ATTACH vert
      ATTACH frag
      FRAMEBUFFER_SIZE 1920 1080
      BIND BUFFER framebuffer AS color LOCATION 0
    END
    CLEAR_COLOR pipeline 0 0 0 255
    CLEAR pipeline
    RUN pipeline DRAW_RECT POS 0 0 SIZE 1920 1080
  '';
}
