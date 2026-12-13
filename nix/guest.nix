# The guest module: what a NixOS guest of the hypervisor runs. sshd, the agent, the input agent, the
# session agent and the home export each listen on virtio-vsock, where the hypervisor dials them.
# Its options, each with its default: `hypervisor.home` (the first normal user's home, exported for
# the Mac to mount), `hypervisor.ssh.enable` (sshd on vsock port 22) and `hypervisor.sound.enable`
# (virtio-snd's settings for the Mac's devices).
#
# Any guest service is reached from the Mac the same way: a socket unit listening on a vsock port,
# and a forward (`hypervisor apply <name> --forward <address>:<port>=vsock:<port>`) whose listener
# on the Mac carries each connection there. For example:
#
#   systemd.sockets.web = {
#     wantedBy = [ "sockets.target" ];
#     listenStreams = [ "vsock::8080" ];
#   };
#
# with `web.service` taking the socket as socket-activated services do.
self:
{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  agent = self.packages.${pkgs.stdenv.hostPlatform.system}.hypervisor-agent;
  cfg = config.hypervisor;
  user = cfg.home;
  sshd = config.services.openssh;

  # The Rosetta runtime's virtiofs tag (`ROSETTA_TAG` in the hypervisor) and its mount point.
  rosettaTag = "rosetta";
  rosetta = "/run/rosetta";
  # binfmt_misc's entry for x86-64 ELF binaries with the runtime as interpreter: argv[0] kept (P),
  # the binary's credentials (C), the interpreter opened once at registration (F).
  rosettaBinfmt =
    with utils.binfmtMagics.x86_64-linux;
    ":rosetta:M::${magicOrExtension}:${mask}:${rosetta}/rosetta:PCF";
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
        The user whose home the Mac mounts (`hypervisor apply` mounts it unless `--no-home`),
        exported as the SMB share named for the guest's host name on vsock port 445; `null`, no
        export.
      '';
    };

    ssh.enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        The system's sshd on vsock port 22, one `sshd -i` per connection, which `hypervisor
        connect` reaches, with the system's sshd configuration and host keys (so
        `services.openssh` is enabled). Its TCP port stays closed unless
        `services.openssh.openFirewall` is set.
      '';
    };

    sound.enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        virtio-snd's settings for the Mac's sound devices (which `hypervisor apply` offers
        unless `--no-sound`): a 10 s wait for the Mac to answer, and 2 ms periods. Without them
        the first start of the Mac's output can time out, and a capture loses frames.
      '';
    };
  };

  config = lib.mkMerge [
    {
      # The vsock transport's driver, loaded before the system's sockets start. virtiofs and
      # virtio-snd load from the root by their modalias; the balloon's driver is built into the
      # kernel.
      boot.initrd.availableKernelModules = [ "vmw_vsock_virtio_transport" ];

      # systemd-boot starts the default entry at once; a key held at start shows the menu.
      boot.loader.timeout = lib.mkDefault 0;

      # systemd-networkd takes the NAT's DHCP lease without dhcpcd's ARP probe of the offered
      # address, which held the lease about 5 s.
      networking.useNetworkd = lib.mkDefault true;

      # A stop from the Mac is the ACPI power button (PNP0C0C, signalled through the PL061 GPIO
      # ARMH0061): logind powers off on it even when a session holds an inhibitor. The hypervisor
      # waits up to 45 s for the power-off, within launchd's 60 s before SIGKILL, so no unit may
      # hold the shutdown longer than 15 s, nor a user's manager longer than 20 s.
      services.logind.settings.Login = {
        HandlePowerKey = lib.mkDefault "poweroff";
        PowerKeyIgnoreInhibited = lib.mkDefault true;
      };
      systemd.settings.Manager.DefaultTimeoutStopSec = lib.mkDefault "15s";
      systemd.user.settings.Manager.DefaultTimeoutStopSec = lib.mkDefault "15s";
      systemd.services."user@".serviceConfig.TimeoutStopSec = lib.mkDefault "20s";

      # A root file system the initrd's fsck finds damaged is repaired (`e2fsck -y`): under the
      # default, preen (`-p`), fsck stops at the first problem it may not fix alone, the initrd
      # falls to its emergency shell, and with `boot.panic_on_fail` the guest reboots into the
      # same check without end. Nobody answers a guest's console.
      boot.kernelParams = [ "fsck.repair=yes" ];

      # `test_power`'s battery and AC adapter, which the agent sets to the Mac's (`test_battery`,
      # `test_ac`); `uinput`, for the window's keyboard and pointer (below).
      boot.kernelModules = [
        "test_power"
        "uinput"
      ];

      # The displays' frame clock is the Mac screen's: virtio-gpu fences each flush of a primary
      # plane and sends the commit's flip event when the device answers it, at the screen's
      # refresh (`F_FLUSH_REFRESH`). The patch is Linux 7.3's driver's; an older kernel keeps
      # the vblank timer's events.
      boot.kernelPatches =
        lib.optionals (lib.versionAtLeast config.boot.kernelPackages.kernel.version "7.3")
          [
            {
              name = "virtio-gpu-flush-refresh";
              patch = ./virtio-gpu-flush-refresh.patch;
            }
          ];

      # The disk is an SSD: not rotational, and no I/O scheduler. It takes no discards: a discard
      # limit of 0 makes the block layer refuse every one (fstrim, the `discard` mount option,
      # blkdiscard) with EOPNOTSUPP, since Virtualization.framework's virtio-blk offers discard
      # and has no setting to withhold it.
      services.udev.extraRules = ''
        ACTION=="add|change", SUBSYSTEM=="block", KERNEL=="vd[a-z]", ATTR{queue/rotational}="0", ATTR{queue/scheduler}="none", ATTR{queue/discard_max_bytes}="0"
      '';
      services.fstrim.enable = false;

      # A history of CPU, memory, swap, disk and network: sysstat's sadc samples each minute, disks
      # included, into /var/log/sa, which keeps seven days; `sar` reads it.
      services.sysstat = {
        enable = lib.mkDefault true;
        collect-frequency = lib.mkDefault "*:*:00";
        collect-args = lib.mkDefault "-S DISK 1 1";
      };

      # The agent on vsock port 1024: one `hypervisor-agent` per connection, as root, with the
      # connection as its standard input and output.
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

      # The notification server on each user's session bus: `hypervisor-agent notifications`
      # owns `org.freedesktop.Notifications` (D-Bus activated) and leaves each notification in
      # /run/hypervisor/notifications, where the agent collects it for the Mac.
      systemd.tmpfiles.rules = [ "d /run/hypervisor/notifications 1733 root root -" ];
      services.dbus.packages = [
        (pkgs.writeTextDir "share/dbus-1/services/org.freedesktop.Notifications.service" ''
          [D-BUS Service]
          Name=org.freedesktop.Notifications
          Exec=${lib.getExe agent} notifications
          SystemdService=hypervisor-notifications.service
        '')
      ];
      systemd.user.services.hypervisor-notifications = {
        description = "Notifications shown on the Mac";
        serviceConfig = {
          Type = "dbus";
          BusName = "org.freedesktop.Notifications";
          ExecStart = "${lib.getExe agent} notifications";
        };
      };

      # Rosetta, when the hypervisor shares it (`--rosetta`): the runtime mounted at
      # /run/rosetta and registered with binfmt_misc, which is mounted first when no other entry
      # has mounted it. Without the share the unit is skipped.
      systemd.services.hypervisor-rosetta = {
        description = "Rosetta for x86-64 binaries";
        wantedBy = [ "multi-user.target" ];
        after = [ "systemd-udev-trigger.service" ];
        path = [ pkgs.util-linux ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          # The virtiofs devices are bound once udev has handled the coldplug events.
          ExecCondition = "${pkgs.runtimeShell} -c 'udevadm settle; grep -qsx ${rosettaTag} /sys/fs/virtiofs/*/tag'";
        };
        script = ''
          binfmt=/proc/sys/fs/binfmt_misc
          mountpoint -q $binfmt || mount -t binfmt_misc binfmt_misc $binfmt
          mountpoint -q ${rosetta} || mount --mkdir -t virtiofs ${rosettaTag} ${rosetta}
          [ -e $binfmt/rosetta ] || printf '%s\n' '${rosettaBinfmt}' > $binfmt/register
        '';
      };

      # A guest's niri puts its pointer on virtio-gpu's cursor plane, whose image the Mac's own
      # cursor shows over the window.
      programs.niri.package = lib.mkDefault (pkgs.callPackage ./niri.nix { });

      # The pointer's images: without a cursor theme niri draws its one built-in arrow, 64 pixels
      # taken as an image of the output's scale rounded up, a third of the size it draws a
      # theme's at scale 2.25, and shows it for every shape.
      xdg.icons.fallbackCursorThemes = lib.mkDefault [ "Adwaita" ];
      environment.systemPackages = [
        pkgs.adwaita-icon-theme
      ]
      ++ lib.optional config.services.sysstat.enable pkgs.sysstat;

      # Vulkan through Venus, and OpenGL through zink on it.
      hardware.graphics.package = pkgs.callPackage ./mesa.nix { };

      # Venus gives out a sync file without first waiting on the CPU for the GPU work it stands
      # for. The guest's kernel signals the file when the Mac's GPU has finished that work, and a
      # reader of the buffer it is attached to waits on it, so a client records its next frame
      # while the Mac draws the last.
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

      # The window's keyboard and pointer on vsock port 1025: one `hypervisor-agent input` per
      # connection, whose uinput keyboard and pointer last as long as the connection.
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

      # The session agent on vsock port 1026 while a user's graphical session runs: one
      # `hypervisor-agent session` per connection, as that user, carrying the session's clipboard
      # through the compositor's ext-data-control-v1.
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

    (lib.mkIf cfg.ssh.enable {
      # The system's sshd, its configuration and its host keys serve the vsock sessions, which are
      # its only ones: its TCP port stays closed in the firewall.
      services.openssh.enable = true;
      services.openssh.openFirewall = lib.mkDefault false;

      # systemd-ssh-generator's own vsock:22 socket is off; hypervisor-ssh holds the port.
      systemd.generators.systemd-ssh-generator = "/dev/null";

      # sshd on vsock port 22: one `sshd -i` per connection, after the host keys exist, depending
      # on nothing else in the guest. A switch leaves running connections alone, so a changed
      # template (a new sshd, a new configuration) applies to the next connection.
      systemd.sockets.hypervisor-ssh = {
        description = "SSH on vsock";
        wantedBy = [ "sockets.target" ];
        listenStreams = [ "vsock::22" ];
        socketConfig = {
          Accept = true;
          TriggerLimitIntervalSec = 0;
        };
      };
      systemd.services."hypervisor-ssh@" = {
        description = "SSH per-connection daemon on vsock";
        restartIfChanged = false;
        wants = [ "sshd-keygen.service" ];
        after = [ "sshd-keygen.service" ];
        path = [ sshd.package ];
        environment.LD_LIBRARY_PATH = config.system.nssModules.path;
        serviceConfig = {
          ExecStart = "-${lib.getExe' sshd.package "sshd"} -i -D -f /etc/ssh/sshd_config";
          KillMode = "process";
          StandardInput = "socket";
          StandardError = "journal";
        };
      };
    })

    (lib.mkIf cfg.sound.enable {
      # virtio-snd waits up to 10 s for the Mac to answer a request (1 s by default): the first
      # start of the Mac's output device in the login session takes up to 4.3 s.
      #
      # The Mac fills a capture buffer of more than 768 frames only in part, and the driver counts
      # it as full: periods of 2 ms hold every buffer to 768 frames at most.
      boot.kernelParams = [
        "virtio_snd.msg_timeout_ms=10000"
        "virtio_snd.pcm_period_ms_min=2"
        "virtio_snd.pcm_period_ms_max=2"
      ];
    })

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
