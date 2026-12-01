# The scratch guest with a desktop, for the display checks: the GPU scratch guest plus niri, started
# for the user `scratch` at boot, and a terminal.
{ pkgs, ... }:
{
  imports = [ ./scratch-gpu.nix ];

  # niri renders with llvmpipe: the guest has Vulkan (Venus) but no GL on the GPU, as the Mac's
  # renderer exports no dma-buf (EVIDENCE §J), and niri otherwise refuses software EGL.
  programs.niri = {
    enable = true;
    package = pkgs.niri.overrideAttrs (old: {
      # llvmpipe has no render node: its renderer is keyed by the device's own render node.
      postPatch = (old.postPatch or "") + ''
        substituteInPlace src/backend/tty.rs \
          --replace-fail '!egl_device.is_software(),' 'true,' \
          --replace-fail '.unwrap_or(node);' '.unwrap_or(node.node_with_type(NodeType::Render).and_then(Result::ok).unwrap_or(node));'
      '';
    });
  };
  services.greetd = {
    enable = true;
    settings.default_session = {
      command = "niri-session";
      user = "scratch";
    };
  };

  environment.systemPackages = with pkgs; [
    foot
    wayland-utils
    grim
    wlr-randr
    # libinput debug-events and evtest show what the window's input becomes.
    libinput
    evtest
    wev
    # eglinfo: GL through zink on Venus.
    mesa-demos
  ];
}
