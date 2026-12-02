# The scratch guest with a desktop: the GPU scratch guest plus niri, started for the user `scratch`
# at boot, a terminal, glmark2 and Firefox.
{ lib, pkgs, ... }:
{
  imports = [ ./scratch-gpu.nix ];

  programs.niri.enable = true;
  # niri's default configuration, with the power key left to logind, which powers off at the
  # hypervisor's stop request (niri would suspend), and the mouse without acceleration: its
  # motion arrives accelerated by macOS.
  environment.etc."niri/config.kdl".source = pkgs.runCommand "niri-config.kdl" { } ''
    sed 's/^input {$/input {\n    disable-power-key-handling/' ${pkgs.niri.src}/resources/default-config.kdl > $out
    grep -q disable-power-key-handling $out
    sed -i '/^    mouse {$/,/^    }$/ s|// accel-profile "flat"|accel-profile "flat"|' $out
    grep -q '^        accel-profile "flat"' $out
    ${lib.getExe pkgs.niri} validate -c $out
  '';
  # The session starts without waiting for an address.
  networking.dhcpcd.wait = "background";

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
