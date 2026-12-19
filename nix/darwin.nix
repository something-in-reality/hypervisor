# The Mac's side, for nix-darwin: `services.hypervisor`. Hypervisor.app installed and signed for
# one user at each activation, `hypervisor` on the PATH, and the guests declared here applied with
# `hypervisor apply`, as anything else applies a guest: each runs as a launchd agent of that user
# (`local.hypervisor.guest.<name>`), which `apply` creates.
#
# A guest whose declaration is removed is left as it is, with its disk: `hypervisor delete <name>`
# removes it. Guests applied by other means (a shell, a daemon) are never touched.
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
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};

  # `hypervisor` as the user who runs the guests: run by root (an activation, a daemon), it runs
  # again as that user; by anyone else, as themselves. The program is the installed app, which
  # carries the virtualization entitlement.
  wrapper = pkgs.writeShellScriptBin "hypervisor" ''
    if [ "$(/usr/bin/id -u)" = 0 ]; then
      exec /usr/bin/sudo --user=${lib.escapeShellArg cfg.user} --set-home -- "$0" "$@"
    fi
    exec "$HOME/Applications/Hypervisor.app/Contents/MacOS/hypervisor" "$@"
  '';

  size = types.strMatching "[0-9]+ ?(B|KiB|MiB|GiB|TiB)";

  guest = types.submodule {
    options = {
      memory = mkOption {
        type = types.nullOr size;
        default = null;
        example = "12GiB";
        description = "The guest's memory, lowered live; `null` is the Mac's less 2 GiB.";
      };
      disk = mkOption {
        type = types.nullOr size;
        default = null;
        example = "200GiB";
        description = "The disk's size: it grows to at least this at a start.";
      };
      image = mkOption {
        type = types.nullOr types.path;
        default = null;
        description = ''
          A disk image the guest's disk is made from when it has none: raw, or compressed with
          zstd. Read once, at the first activation that applies the guest; the disk is the
          guest's from then on.
        '';
      };
      credentials = mkOption {
        type = types.attrsOf types.str;
        default = { };
        example = {
          locket = "/run/secrets/vm.cred";
        };
        description = ''
          systemd credentials of a disk made from `image`: each file, read as root at an
          activation before the guest has its disk, is written to
          `/loader/credentials/<name>.cred` on the new disk's ESP.
        '';
      };
      home = mkOption {
        type = types.bool;
        default = true;
        description = ''
          Mount the guest's home at `~/<name>` while it runs, when the guest exports it (the guest
          module's `hypervisor.home`).
        '';
      };
      sound = {
        output = mkOption {
          type = types.bool;
          default = true;
          description = "Give the guest the Mac's sound output.";
        };
        input = mkOption {
          type = types.bool;
          default = true;
          description = "Give the guest the Mac's microphone; macOS asks for permission once.";
        };
      };
      nestedVirtualization = mkOption {
        type = types.bool;
        default = false;
        description = "Give the guest `/dev/kvm`, where the Mac supports it.";
      };
      rosetta = mkOption {
        type = types.bool;
        default = false;
        description = "Run x86-64 binaries in the guest through Rosetta, where it is installed.";
      };
      shares = mkOption {
        type = types.listOf (
          types.submodule {
            options = {
              path = mkOption {
                type = types.str;
                description = "A directory of the Mac, absolute.";
              };
              readOnly = mkOption {
                type = types.bool;
                default = false;
              };
            };
          }
        );
        default = [ ];
        description = "Mac directories the guest mounts (virtiofs), each under its tag.";
      };
      forwards = mkOption {
        type = types.listOf (
          types.submodule {
            options = {
              listen = mkOption {
                type = types.str;
                example = "127.0.0.1:8080";
                description = "The Mac's TCP address, `<address>:<port>`.";
              };
              guest = mkOption {
                type = types.ints.u32;
                description = "The guest's vsock port each connection is carried to.";
              };
            };
          }
        );
        default = [ ];
        description = "TCP listeners on the Mac carried to guest vsock ports.";
      };
      usb = mkOption {
        type = types.listOf (
          types.submodule {
            options = {
              image = mkOption {
                type = types.str;
                description = "A disk image of the Mac, absolute.";
              };
              readOnly = mkOption {
                type = types.bool;
                default = false;
              };
            };
          }
        );
        default = [ ];
        description = "Disk images the guest has as USB mass storage.";
      };
      labels = mkOption {
        type = types.attrsOf types.str;
        default = { };
        description = "Labels recorded with the guest; `hypervisor list` shows them.";
      };
    };
  };

  # `hypervisor apply <name> …` for a declared guest.
  apply =
    name: guest:
    let
      flag = condition: argument: lib.optional condition argument;
      readOnly = path: readOnly: "${path}${lib.optionalString readOnly ":ro"}";
    in
    [
      "apply"
      name
    ]
    ++ lib.optionals (guest.memory != null) [
      "--memory"
      guest.memory
    ]
    ++ lib.optionals (guest.disk != null) [
      "--disk"
      guest.disk
    ]
    ++ flag (!guest.home) "--no-home"
    ++ flag (!guest.sound.output && !guest.sound.input) "--no-sound"
    ++ flag (guest.sound.output && !guest.sound.input) "--sound=output"
    ++ flag (guest.sound.input && !guest.sound.output) "--sound=input"
    ++ flag guest.nestedVirtualization "--nested-virtualization"
    ++ flag guest.rosetta "--rosetta"
    ++ map (share: "--share=${readOnly share.path share.readOnly}") guest.shares
    ++ map (forward: "--forward=${forward.listen}=vsock:${toString forward.guest}") guest.forwards
    ++ map (usb: "--usb=${readOnly usb.image usb.readOnly}") guest.usb
    ++ lib.mapAttrsToList (key: value: "--label=${key}=${value}") guest.labels
    ++ lib.optionals (guest.image != null) [
      "--image"
      "${guest.image}"
    ];

  # A declared guest's apply in the activation, which runs as root; one that is not applied (its
  # image, a refused change, no login session for its agent yet) is said and does not stop the
  # activation. Before the guest has its disk, `~/.hypervisor/<name>/disk.raw` of `user`, its
  # credentials reach `user` as systemd's `LoadCredential=` hands them to a service: root reads
  # each file that exists and copies it, mode 0400 and the user's, into a fresh directory of the
  # user's, mode 0700, which is removed after the apply whatever its outcome. Every declared
  # credential is passed, so one whose file is absent fails the apply that makes the disk. The
  # directory is in /tmp, which the user can reach: root's own temporary directory may not be. Once
  # the guest has its disk, no credential is read or copied.
  activate =
    name: guest:
    let
      user = lib.escapeShellArg cfg.user;
      # The apply, passing each of `credentials` from the directory `$hypervisor_credentials`.
      applied = credentials: ''
        ${lib.getExe wrapper} ${lib.escapeShellArgs (apply name guest)} ${
          lib.concatMapStrings (
            credential:
            ''--credential=${lib.escapeShellArg credential}="$hypervisor_credentials"/${lib.escapeShellArg credential} ''
          ) credentials
        }\
          || echo "hypervisor: guest \`${name}\` not applied" >&2
      '';
      copied = ''
        hypervisor_credentials=$(/usr/bin/mktemp -d /tmp/hypervisor-credentials.XXXXXXXX) || hypervisor_credentials=
        if [ -n "$hypervisor_credentials" ] && /usr/sbin/chown ${user} "$hypervisor_credentials"; then
          ${lib.concatStrings (
            lib.mapAttrsToList (credential: file: ''
              if [ -e ${lib.escapeShellArg file} ]; then
                /usr/bin/install -o ${user} -m 0400 ${lib.escapeShellArg file} "$hypervisor_credentials"/${lib.escapeShellArg credential} \
                  || echo "hypervisor: credential \`${credential}\` of guest \`${name}\` not copied" >&2
              fi
            '') guest.credentials
          )}
          ${applied (lib.attrNames guest.credentials)}
        else
          echo "hypervisor: guest \`${name}\` not applied: no directory for its credentials" >&2
        fi
        if [ -n "$hypervisor_credentials" ]; then /bin/rm -rf "$hypervisor_credentials" || true; fi
      '';
    in
    if guest.credentials == { } then
      applied [ ]
    else
      ''
        hypervisor_home=$(/usr/bin/dscl . -read /Users/${user} NFSHomeDirectory | /usr/bin/sed 's/^NFSHomeDirectory: //')
        if [ -n "$hypervisor_home" ] && [ -e "$hypervisor_home"/.hypervisor/${lib.escapeShellArg name}/disk.raw ]; then
          ${applied [ ]}
        else
          ${copied}
        fi
      '';
in
{
  options.services.hypervisor = {
    enable = lib.mkEnableOption "Linux guests through Virtualization.framework";

    user = mkOption {
      type = types.str;
      default = config.system.primaryUser;
      defaultText = lib.literalExpression "config.system.primaryUser";
      description = ''
        The user whose guests these are: the app is installed in their `~/Applications`, signed
        with their identity, and each guest is their launchd agent, in their login session.
      '';
    };

    package = mkOption {
      type = types.package;
      default = packages.hypervisor;
      defaultText = lib.literalExpression "hypervisor.packages.\${system}.hypervisor";
      description = "The unsigned Hypervisor.app, which each activation installs and signs.";
    };

    identity = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "/run/secrets/hypervisor-identity";
      description = ''
        A file holding the code-signing key and certificate, in PEM, readable by `user`. `null`:
        `~/.hypervisor/identity.pem`, created when missing. macOS grants permissions to the
        identity, so the same one keeps them across releases.
      '';
    };

    guests = mkOption {
      type = types.attrsOf guest;
      default = { };
      description = ''
        Guests applied at each activation with `hypervisor apply`, by name (lowercase letters,
        digits and `-`). A guest's definition is what is declared here; removing the declaration
        leaves the guest.
      '';
    };

    command = mkOption {
      type = types.str;
      readOnly = true;
      default = lib.getExe wrapper;
      defaultText = lib.literalMD "the `hypervisor` wrapper";
      description = ''
        `hypervisor`, run as `user`: what a daemon running as root runs to apply, delete and
        list the user's guests.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions =
      lib.mapAttrsToList (name: _: {
        assertion = builtins.match "[a-z0-9-]+" name != null;
        message = "services.hypervisor.guests.${name}: a guest's name is lowercase letters, digits and `-`.";
      }) cfg.guests
      ++ lib.concatLists (
        lib.mapAttrsToList (
          name: guest:
          lib.mapAttrsToList (credential: _: {
            assertion =
              builtins.match "[A-Za-z0-9._@-]+" credential != null && credential != "." && credential != "..";
            message = "services.hypervisor.guests.${name}.credentials.${credential}: a credential's name is letters, digits, `.`, `_`, `-` and `@`, not `.` or `..`.";
          }) guest.credentials
        ) cfg.guests
      );

    environment.systemPackages = [ wrapper ];

    # As the user, who holds the signing identity; it does nothing when this build is installed
    # already. Then each declared guest (`activate`).
    system.activationScripts.postActivation.text = lib.mkAfter ''
      /usr/bin/sudo --user=${lib.escapeShellArg cfg.user} --set-home -- \
        ${lib.getExe packages.hypervisor-install} \
        --app ${cfg.package}/Applications/Hypervisor.app \
        ${lib.optionalString (cfg.identity != null) "--identity ${lib.escapeShellArg cfg.identity}"} \
        > /dev/null
      ${lib.concatStrings (lib.mapAttrsToList activate cfg.guests)}
    '';
  };
}
