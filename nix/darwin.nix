# The Mac's side, for nix-darwin: `services.hypervisor` installs Hypervisor.app, signed for one user,
# and puts `hypervisor` on the PATH.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.services.hypervisor;
  user = lib.escapeShellArg cfg.user;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};

  # The installed app's program. Root runs it as the user, in their login session.
  wrapper = pkgs.writeShellScriptBin "hypervisor" ''
    if [ "$(/usr/bin/id -u)" = 0 ]; then
      exec /bin/launchctl asuser "$(/usr/bin/id -u ${user})" \
        /usr/bin/sudo --user=${user} --set-home -- "$0" "$@"
    fi
    exec "$HOME/Applications/Hypervisor.app/Contents/MacOS/hypervisor" "''${@:---help}"
  '';
in
{
  options.services.hypervisor = {
    enable = lib.mkEnableOption "Linux guests through Virtualization.framework";

    user = mkOption {
      type = types.str;
      default = config.system.primaryUser;
      defaultText = lib.literalExpression "config.system.primaryUser";
      description = "The user whose guests these are. The app is in their `~/Applications`.";
    };

    package = mkOption {
      type = types.package;
      default = packages.hypervisor;
      defaultText = lib.literalExpression "hypervisor.packages.\${system}.hypervisor";
      description = "The unsigned Hypervisor.app.";
    };

    identity = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "/run/secrets/hypervisor-identity";
      description = ''
        A PEM file with the key and the certificate that sign the app, readable by `user`; `null` is
        `~/.hypervisor/identity.pem`, which is made if it is missing. macOS gives its permissions to
        the identity.
      '';
    };

    command = mkOption {
      type = types.str;
      readOnly = true;
      default = lib.getExe wrapper;
      defaultText = lib.literalMD "the `hypervisor` command";
      description = "`hypervisor`, which also root can run for the user's guests.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ wrapper ];

    system.activationScripts.postActivation.text = lib.mkAfter ''
      /usr/bin/sudo --user=${user} --set-home -- \
        ${lib.getExe packages.hypervisor-install} \
        --app ${cfg.package}/Applications/Hypervisor.app \
        ${lib.optionalString (cfg.identity != null) "--identity ${lib.escapeShellArg cfg.identity}"} \
        > /dev/null
    '';
  };
}
