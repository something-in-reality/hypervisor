# The guest module: what a NixOS guest of the hypervisor runs.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  user = config.hypervisor.home;
  agent = self.packages.${pkgs.stdenv.hostPlatform.system}.hypervisor-agent;
in
{
  options.hypervisor = {
    home = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      # The first normal user by name, as `users.users` orders them; none without one.
      default =
        let
          normal = lib.filter (user: user.isNormalUser) (lib.attrValues config.users.users);
        in
        if normal == [ ] then null else (lib.head normal).name;
      defaultText = lib.literalMD "the first user with `isNormalUser`, by name; `null` when there is none";
      description = ''
        The user whose home the Mac mounts at `~/<guest>` when the guest's `config.toml` has
        `home = true`: an SMB share named for the host name, on vsock port 445.
      '';
    };
  };

  config = lib.mkMerge [
    {
      # The vsock transport's driver, loaded before the system's sockets start.
      boot.initrd.availableKernelModules = [ "vmw_vsock_virtio_transport" ];

      # systemd-boot starts the default entry at once; a key held at start shows the menu.
      boot.loader.timeout = lib.mkDefault 0;

      # dhcpcd probes an offered address for about 5 s before it takes it.
      networking.useNetworkd = lib.mkDefault true;

      # The Mac stops the guest by its power button, and cuts its power after 45 s.
      services.logind.settings.Login = {
        HandlePowerKey = lib.mkDefault "poweroff";
        PowerKeyIgnoreInhibited = lib.mkDefault true;
      };
      systemd.settings.Manager.DefaultTimeoutStopSec = lib.mkDefault "15s";
      systemd.user.settings.Manager.DefaultTimeoutStopSec = lib.mkDefault "15s";
      systemd.services."user@".serviceConfig.TimeoutStopSec = lib.mkDefault "20s";

      boot.kernelParams = [
        # A damaged root file system is repaired, as nobody is at the console to answer.
        "fsck.repair=yes"
        # The Mac's output device takes up to 4.3 s to start, and the driver gives up after 1 s.
        "virtio_snd.msg_timeout_ms=10000"
        # The Mac fills a capture buffer of more than 768 frames only in part.
        "virtio_snd.pcm_period_ms_min=2"
        "virtio_snd.pcm_period_ms_max=2"
      ];

      # The Mac's battery and power adapter, and its keyboard and pointer.
      boot.kernelModules = [
        "test_power"
        "uinput"
      ];

      # The displays' frame clock is the Mac screen's (`F_FLUSH_REFRESH`).
      boot.kernelPatches =
        lib.optionals (lib.versionAtLeast config.boot.kernelPackages.kernel.version "7.3")
          [
            {
              name = "virtio-gpu-flush-refresh";
              patch = ./virtio-gpu-flush-refresh.patch;
            }
          ];

      # The disk is an SSD. It takes no discards: with them, Virtualization.framework has given a
      # guest wrong data.
      services.udev.extraRules = ''
        ACTION=="add|change", SUBSYSTEM=="block", KERNEL=="vd[a-z]", ATTR{queue/rotational}="0", ATTR{queue/scheduler}="none", ATTR{queue/discard_max_bytes}="0"
      '';
      services.fstrim.enable = false;

      # Each agent takes a connection from the Mac as its standard input and output: the system's as
      # root, the one for the keyboard and pointer, and the session's for the clipboard and the
      # displays' places.
      systemd.sockets.hypervisor-agent = {
        description = "Hypervisor agent on vsock";
        wantedBy = [ "sockets.target" ];
        listenStreams = [ "vsock::1024" ];
        socketConfig.Accept = true;
      };
      systemd.services."hypervisor-agent@" = {
        description = "Hypervisor agent";
        serviceConfig = {
          ExecStart = lib.getExe agent;
          StandardInput = "socket";
          StandardOutput = "socket";
          StandardError = "journal";
        };
      };

      # niri with its pointer on the cursor plane, whose image the Mac's cursor shows.
      programs.niri.package = lib.mkDefault (pkgs.callPackage ./niri.nix { });

      # Without a cursor theme niri shows one small arrow for every shape.
      xdg.icons.fallbackCursorThemes = lib.mkDefault [ "Adwaita" ];
      environment.systemPackages = [ pkgs.adwaita-icon-theme ];

      # Vulkan through Venus, and OpenGL through zink on it.
      hardware.graphics.package = pkgs.callPackage ./mesa.nix { };

      # Venus gives out a sync file without waiting for the GPU work that it stands for.
      environment.etc."drirc".text = ''
        <?xml version="1.0" standalone="yes"?>
        <driconf>
          <device driver="venus">
            <application name="Default">
              <option name="venus_implicit_fencing" value="true" />
            </application>
          </device>
        </driconf>
      '';

      systemd.sockets.hypervisor-input = {
        description = "Hypervisor input on vsock";
        wantedBy = [ "sockets.target" ];
        listenStreams = [ "vsock::1025" ];
        socketConfig.Accept = true;
      };
      systemd.services."hypervisor-input@" = {
        description = "Hypervisor input";
        serviceConfig = {
          ExecStart = "${lib.getExe agent} input";
          StandardInput = "socket";
          StandardOutput = "journal";
          StandardError = "journal";
        };
      };

      systemd.user.sockets.hypervisor-session = {
        description = "Hypervisor session agent on vsock";
        partOf = [ "graphical-session.target" ];
        wantedBy = [ "graphical-session.target" ];
        listenStreams = [ "vsock::1026" ];
        socketConfig.Accept = true;
      };
      systemd.user.services."hypervisor-session@" = {
        description = "Hypervisor session agent";
        serviceConfig = {
          ExecStart = "${lib.getExe agent} session";
          StandardInput = "socket";
          StandardOutput = "socket";
          StandardError = "journal";
        };
      };
    }
    (lib.mkIf (user != null) {
      # The user's home as the SMB 3 share named for the host, on loopback alone, every connection
      # a guest's and every file operation as that user.
      services.samba = {
        enable = true;
        nmbd.enable = false;
        winbindd.enable = false;
        settings = {
          global = {
            "server min protocol" = "SMB3";
            "smb ports" = "445";
            "disable netbios" = "yes";
            interfaces = "127.0.0.1";
            "bind interfaces only" = "yes";
            "hosts allow" = "127.0.0.1";
            "hosts deny" = "ALL";
            # The hypervisor mounts without a password.
            "map to guest" = "Bad User";
            "load printers" = "no";
            printing = "bsd";
            "printcap name" = "/dev/null";
            "disable spoolss" = "yes";
            # macOS's metadata and extended attributes as the files' extended attributes, and
            # names in their own characters.
            "vfs objects" = "catia fruit streams_xattr";
            "fruit:encoding" = "native";
            # Finder's per-folder view settings stay off the guest's disk.
            "veto files" = "/.DS_Store/";
            "delete veto files" = "yes";
          };
          ${config.networking.hostName} = {
            path = config.users.users.${user}.home;
            "read only" = "no";
            "guest ok" = "yes";
            "guest only" = "yes";
            "force user" = user;
            "force group" = config.users.users.${user}.group;
            # Names as ext4 holds them, without a search for another case.
            "case sensitive" = "yes";
            browseable = "no";
          };
        };
      };

      # smbd listens on loopback alone, so it starts without waiting for the network. A switch
      # reloads it (smb.conf read again, connections kept) instead of restarting it, which would end
      # the Mac's mount; a new smbd binary runs from the next boot.
      systemd.services.samba-smbd = {
        after = lib.mkForce [ "network.target" ];
        wants = lib.mkForce [ ];
        reloadIfChanged = true;
      };

      # vsock port 445 proxied to smbd on 127.0.0.1:445.
      systemd.sockets.hypervisor-home = {
        description = "SMB home export on vsock";
        wantedBy = [ "sockets.target" ];
        listenStreams = [ "vsock::445" ];
      };
      # A switch leaves the running proxy, and with it the Mac's connection, alone.
      systemd.services.hypervisor-home = {
        description = "SMB home export on vsock";
        restartIfChanged = false;
        requires = [ "samba-smbd.service" ];
        after = [ "samba-smbd.service" ];
        serviceConfig.ExecStart = "${config.systemd.package}/lib/systemd/systemd-socket-proxyd 127.0.0.1:445";
      };
    })
  ];
}
