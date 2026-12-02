# The scratch guest with a desktop, for the display checks: the GPU scratch guest plus niri, started
# for the user `scratch` at boot, and a terminal.
{ lib, pkgs, ... }:
{
  imports = [ ./scratch-gpu.nix ];

  programs.niri.enable = true;
  # niri's default configuration, with the pointer composited into the frame (the device shows
  # the primary plane only) and the power key left to logind, which powers off at the
  # hypervisor's stop request; niri would suspend.
  environment.etc."niri/config.kdl".source = pkgs.runCommand "niri-config.kdl" { } ''
    sed 's/^input {$/input {\n    disable-power-key-handling/' ${pkgs.niri.src}/resources/default-config.kdl > $out
    grep -q disable-power-key-handling $out
    echo 'debug { disable-cursor-plane; }' >> $out
    ${lib.getExe pkgs.niri} validate -c $out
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
    # eglinfo: GL through virgl; glmark2: its rate.
    mesa-demos
    glmark2
    firefox
  ];
}
