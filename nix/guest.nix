# The guest module: what a NixOS guest of the hypervisor runs.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  agent = self.packages.${pkgs.stdenv.hostPlatform.system}.hypervisor-agent;
in
{
  config = {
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
      # The kernel's console is the Mac's `console.log`. systemd asks a terminal of unstated kind and size
      # for them, and waits a second in vain, once in the initrd and once after it.
      "console=hvc0"
      "systemd.tty.term.console=vt220"
      "systemd.tty.rows.console=24"
      "systemd.tty.columns.console=80"
      # After five mounts systemd takes no more for the rest of a second.
      "SYSTEMD_DEFAULT_MOUNT_RATE_LIMIT_BURST=100"
      # After a kernel panic the guest starts again: it has no button for that but the app's end.
      "panic=10"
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
      # The agent needs the compositor, which is up once the target is reached. A socket's default
      # dependencies put it before `sockets.target`, and so before the session.
      after = [ "graphical-session.target" ];
      unitConfig.DefaultDependencies = false;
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
  };
}
