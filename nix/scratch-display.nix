# The scratch guest with a desktop, for the display checks: the GPU scratch guest plus niri, started
# for the user `scratch` at boot, Firefox and a terminal.
{ pkgs, ... }:
{
  imports = [ ./scratch-gpu.nix ];

  programs.niri.enable = true;
  programs.firefox = {
    enable = true;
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
  ];
}
