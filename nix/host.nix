# The Mac's side, for nix-darwin: Hypervisor.app installed and signed at each activation,
# `hypervisor` on the PATH, and one launchd agent of the primary user that runs every guest of
# `hypervisor.guests` (`hypervisor guests <directory>`).
#
# The agent starts once the directory exists and runs until it is stopped: a guest whose file and
# disk appear there is booted, one that stops is booted again, one whose file or disk goes is
# stopped. Who writes the directory, and its permissions, are the caller's: the primary user must
# be able to list it and read and write each guest's file and directory.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.hypervisor;
  user = config.system.primaryUser;
  home = config.system.primaryUserHome;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  program = "${home}/Applications/Hypervisor.app/Contents/MacOS/hypervisor";
in
{
  options.hypervisor = {
    guests = lib.mkOption {
      type = lib.types.str;
      example = "/Library/Application Support/locket/guests";
      description = "The directory whose guests the agent runs: each `<name>.toml` whose `<name>/disk.raw` exists.";
    };
    log = lib.mkOption {
      type = lib.types.str;
      default = "${home}/Library/Logs/hypervisor.log";
      defaultText = lib.literalExpression ''"''${config.system.primaryUserHome}/Library/Logs/hypervisor.log"'';
      description = "The agent's log, every guest's lines among it as `<name>: <line>`. Outside the guests' directory, which the agent's start does not wait on.";
    };
  };

  config = {
    environment.systemPackages = [
      (pkgs.writeShellScriptBin "hypervisor" ''exec ${lib.escapeShellArg program} "$@"'')
    ];

    # As the primary user, who holds the signing identity; it does nothing when this build is
    # installed already.
    system.activationScripts.extraActivation.text = ''
      /usr/bin/sudo --user=${lib.escapeShellArg user} --set-home -- ${lib.getExe packages.hypervisor-install} > /dev/null
    '';

    # In the primary user's login session, where windows, sound and permission prompts live.
    # Started by launchd once the directory exists (no `RunAtLoad`), and again whenever it exits
    # while it does.
    launchd.user.agents.hypervisor.serviceConfig = {
      ProgramArguments = [
        program
        "guests"
        cfg.guests
      ];
      KeepAlive.PathState.${cfg.guests} = true;
      # launchd's longest wait from SIGTERM to SIGKILL; every guest stops within 50 s, together.
      ExitTimeOut = 60;
      # Without a process type launchd throttles the agent's CPU and I/O, and its guests'.
      ProcessType = "Interactive";
      StandardErrorPath = cfg.log;
    };
  };
}
