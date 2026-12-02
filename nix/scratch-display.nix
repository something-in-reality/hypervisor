# The scratch guest with a desktop, for the display checks: the GPU scratch guest plus niri, started
# for the user `scratch` at boot, and a terminal.
{ lib, pkgs, ... }:
{
  imports = [ ./scratch-gpu.nix ];

  # niri composites with llvmpipe: zink on Venus runs on KosmicKrisp (EVIDENCE §P), but
  # KosmicKrisp renders into no linear image, and a dma-buf is linear; niri otherwise refuses
  # software EGL.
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
  # niri's default configuration, with the pointer composited into the frame: the device shows
  # the primary plane only.
  environment.etc."niri/config.kdl".source = pkgs.runCommand "niri-config.kdl" { } ''
    cat ${pkgs.niri.src}/resources/default-config.kdl > $out
    echo 'debug { disable-cursor-plane; }' >> $out
  '';
  # niri is the session: the headless sway of the plain scratch guest does not start.
  systemd.user.services.session.enable = lib.mkForce false;
  systemd.user.services.sway.enable = lib.mkForce false;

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
    # eglinfo: GL through zink on Venus; glmark2: its rate.
    mesa-demos
    glmark2
    firefox
  ];
}
