# The scratch guest with a desktop, for the display checks: the GPU scratch guest plus niri, started
# for the user `scratch` at boot, Firefox and a terminal.
{ pkgs, ... }:
{
  imports = [ ./scratch-gpu.nix ];

  programs.niri.enable = true;
  # Firefox's GL through zink on Venus: the renderer has no GL of its own (Venus only).
  programs.firefox = {
    enable = true;
    package = pkgs.firefox.overrideAttrs (old: {
      buildCommand = old.buildCommand + ''
        wrapProgram $out/bin/firefox --set MESA_LOADER_DRIVER_OVERRIDE zink
      '';
    });
    preferences."gfx.webrender.all" = true;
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
