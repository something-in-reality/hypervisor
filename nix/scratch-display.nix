# The scratch guest with a desktop: the GPU scratch guest plus niri, started for the user `scratch`
# at boot, a terminal, glmark2 and Firefox.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  # niri's session as niri-session starts it, with the login environment's variables imported by
  # name: systemd deprecates `import-environment` without names, which niri-session calls. niri
  # itself gives the user's manager WAYLAND_DISPLAY, NIRI_SOCKET and the desktop's XDG variables.
  session = pkgs.writeShellApplication {
    name = "scratch-niri-session";
    runtimeInputs = [ config.systemd.package ];
    text = ''
      # Every exported variable but the shell's own.
      names=()
      for name in $(compgen -e); do
        case $name in
          PWD | OLDPWD | SHLVL | _) ;;
          *) names+=("$name") ;;
        esac
      done
      systemctl --user reset-failed
      systemctl --user import-environment "''${names[@]}"
      systemctl --user --wait start niri.service
      systemctl --user start --job-mode=replace-irreversibly niri-shutdown.target
      systemctl --user unset-environment \
        WAYLAND_DISPLAY DISPLAY XDG_SESSION_TYPE XDG_CURRENT_DESKTOP NIRI_SOCKET
    '';
  };
in
{
  imports = [ ./scratch-gpu.nix ];

  programs.niri.enable = true;
  # niri's default configuration, with the power key left to logind, which powers off at the
  # hypervisor's stop request (niri would suspend), no shortcut overlay over the first frames, and no
  # animation that a picture could catch halfway.
  environment.etc."niri/config.kdl".source = pkgs.runCommand "niri-config.kdl" { } ''
    sed -e 's/^input {$/input {\n    disable-power-key-handling/' \
      -e 's|^    // skip-at-startup$|    skip-at-startup|' \
      -e '/^animations {$/,/^}$/s|^    // off$|    off|' \
      ${pkgs.niri.src}/resources/default-config.kdl > $out
    grep -q disable-power-key-handling $out
    grep -q '^    skip-at-startup' $out
    grep -q '^    off$' $out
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
      # A login shell, which reads the profile for the environment the session imports.
      command = "${lib.getExe pkgs.bash} -l ${lib.getExe session}";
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
    # eglinfo: GL through zink; glmark2: its rate.
    mesa-demos
    glmark2
    firefox
    # Marionette clients that check what Firefox renders.
    python3
  ];

  # nixpkgs' Mesa beside the guest module's, for comparisons in one boot: its EGL vendor file
  # (`__EGL_VENDOR_LIBRARY_FILENAMES`) and Vulkan driver (`VK_DRIVER_FILES`).
  environment.etc."mesa-stock".source = pkgs.mesa;
}
