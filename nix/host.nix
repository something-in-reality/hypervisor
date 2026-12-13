# The Mac's side, for nix-darwin: Hypervisor.app installed and signed at each activation,
# `hypervisor` on the PATH, and one launchd agent of the primary user, `hypervisor run`, that runs
# every guest of the guests' directory, /Library/Application Support/hypervisor.
#
# A guest is made by writing `<name>.toml` and `<name>/disk.raw` there, and deleted by removing
# either: the agent boots a guest whose file and disk appear, boots again one that stops, and stops
# one whose file or disk goes. The directory is the primary user's, mode 0700. Whatever writes
# there may be root: the directory's one inherited entry gives the primary user, who runs the
# hypervisor, what it needs of each file and directory written there. The hypervisor's own state
# (`identity/`, `running/`) stays in the user's ~/Library/Application Support/hypervisor.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  user = config.system.primaryUser;
  home = config.system.primaryUserHome;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  program = "${home}/Applications/Hypervisor.app/Contents/MacOS/hypervisor";
  # `config::DIRECTORY` in the hypervisor.
  directory = "/Library/Application Support/hypervisor";
  access = lib.concatStringsSep "," [
    "list"
    "search"
    "add_file"
    "add_subdirectory"
    "delete_child"
    "read"
    "write"
    "append"
    "delete"
    "readattr"
    "writeattr"
    "readextattr"
    "writeextattr"
    "readsecurity"
    "file_inherit"
    "directory_inherit"
  ];
in
{
  config = {
    environment.systemPackages = [
      (pkgs.writeShellScriptBin "hypervisor" ''exec ${lib.escapeShellArg program} "$@"'')
    ];

    # As the primary user, who holds the signing identity; it does nothing when this build is
    # installed already. Then the guests' directory, the primary user's, and its one entry, which
    # each file and directory written there inherits.
    system.activationScripts.extraActivation.text = ''
      /usr/bin/sudo --user=${lib.escapeShellArg user} --set-home -- ${lib.getExe packages.hypervisor-install} > /dev/null
      /usr/bin/install -d -o ${lib.escapeShellArg user} -m 0700 ${lib.escapeShellArg directory}
      /bin/chmod -N ${lib.escapeShellArg directory}
      /bin/chmod +a ${lib.escapeShellArg "user:${user} allow ${access}"} ${lib.escapeShellArg directory}
    '';

    # In the primary user's login session, where windows, sound and permission prompts live.
    # Started by launchd once the directory exists (no `RunAtLoad`), and again whenever it exits
    # while it does.
    launchd.user.agents.hypervisor.serviceConfig = {
      ProgramArguments = [
        program
        "run"
      ];
      KeepAlive.PathState.${directory} = true;
      # launchd's longest wait from SIGTERM to SIGKILL; every guest stops within 50 s, together.
      ExitTimeOut = 60;
      # Without a process type launchd throttles the agent's CPU and I/O, and its guests'.
      ProcessType = "Interactive";
      # Every guest's lines among it, as `<name>: <line>`.
      StandardErrorPath = "${home}/Library/Logs/hypervisor.log";
    };
  };
}
