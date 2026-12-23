# A guest for short runs on the Mac: `scratch.local`, whose root logs in with an empty password on the
# console and over ssh, and a user `scratch` with a headless Wayland session.
#
# `system.build.image` is `disk.raw`, a GPT disk systemd-repart writes in the build sandbox: an ESP
# with systemd-boot at the fallback path, one entry, the kernel and the initrd, and an ext4 root
# holding the system's closure. At boot the initrd's systemd-repart grows the root partition into
# the space after it, and systemd-growfs grows its file system to fill it.
{
  config,
  lib,
  pkgs,
  modulesPath,
  ...
}:
let
  toplevel = config.system.build.toplevel;
  efiArch = pkgs.stdenv.hostPlatform.efiArch;

  # The entry that boots the system.
  entry = pkgs.writeText "nixos.conf" ''
    title ${config.system.nixos.distroName}
    linux /EFI/nixos/kernel.efi
    initrd /EFI/nixos/initrd.efi
    options init=${toplevel}/init ${toString config.boot.kernelParams}
  '';
in
{
  imports = [
    "${modulesPath}/image/repart.nix"
    "${modulesPath}/profiles/minimal.nix"
  ];

  networking.hostName = "scratch";
  system.stateVersion = "26.11";
  hypervisor.home = null;

  # The disk image.
  image.repart = {
    enable = true;
    name = "disk";
    partitions = {
      "10-esp" = {
        contents = {
          "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source =
            "${config.systemd.package}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
          "/loader/entries/nixos.conf".source = entry;
          "/EFI/nixos/kernel.efi".source =
            "${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile}";
          "/EFI/nixos/initrd.efi".source =
            "${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile}";
        };
        repartConfig = {
          Type = "esp";
          Format = "vfat";
          Label = "esp";
          SizeMinBytes = "128M";
          SizeMaxBytes = "128M";
        };
      };
      "20-root" = {
        storePaths = [ toplevel ];
        repartConfig = config.systemd.repart.partitions."20-root" // {
          Minimize = "guess";
        };
      };
    };
  };

  # The firmware loads systemd-boot from the disk's ESP; nothing installs a boot loader.
  boot.loader.grub.enable = false;

  # The ESP stays unmounted, so a hard stop leaves no FAT dirty bit for the next boot's fsck to
  # clear: systemd-gpt-auto-generator's automount at /boot is masked, and the boot loader's random
  # seed, which writes to the ESP, is not installed.
  systemd.units."boot.automount".enable = false;
  systemd.suppressedSystemUnits = [ "systemd-boot-random-seed.service" ];

  # The root, last on the disk so it grows into the space after it.
  systemd.repart.partitions."20-root" = {
    Type = "root";
    Label = "root";
    Format = "ext4";
  };
  boot.initrd.systemd.repart.enable = true;
  fileSystems."/" = {
    device = "/dev/disk/by-partlabel/root";
    fsType = "ext4";
    autoResize = true;
  };

  # The initrd's drivers for the virtio disk and the virtio console; the kernel's console on the
  # virtio console, and a reboot 10 s after a panic.
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_console"
  ];
  boot.kernelParams = [
    "console=hvc0"
    "panic=10"
  ];

  users.mutableUsers = false;
  users.users.root.hashedPassword = "";
  services.openssh = {
    enable = true;
    settings = {
      PermitRootLogin = "yes";
      PermitEmptyPasswords = "yes";
    };
  };
  security.pam.services.sshd.allowNullPassword = true;
  services.avahi = {
    enable = true;
    settings.publish = {
      disable-publishing = false;
      publish-addresses = true;
    };
  };

  users.users.scratch = {
    isNormalUser = true;
    uid = 1000;
    home = "/home/scratch";
    # The user's manager, and with it the session, runs from boot.
    linger = true;
  };

  # A Wayland session without a display: sway on wlroots' headless backend, as the graphical
  # session of `scratch` alone. User units are every user's, so `session` starts sway only in the
  # manager of `scratch`, as niri-session starts niri; sway brings up graphical-session.target and
  # gives its socket's name to the user's manager for the session agent.
  systemd.user.services.session = {
    description = "Headless Wayland session";
    wantedBy = [ "default.target" ];
    unitConfig.ConditionUser = "scratch";
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${config.systemd.package}/bin/systemctl --user --no-block start sway.service";
    };
  };
  systemd.user.services.sway = {
    description = "Headless sway";
    bindsTo = [ "graphical-session.target" ];
    before = [ "graphical-session.target" ];
    wants = [ "graphical-session-pre.target" ];
    after = [ "graphical-session-pre.target" ];
    environment = {
      WLR_BACKENDS = "headless";
      WLR_RENDERER = "pixman";
      WLR_LIBINPUT_NO_DEVICES = "1";
    };
    # sway runs `exec` through `sh`.
    path = [ pkgs.bash ];
    serviceConfig.ExecStart = "${pkgs.sway}/bin/sway --config ${pkgs.writeText "sway.conf" ''
      exec ${config.systemd.package}/bin/systemctl --user import-environment WAYLAND_DISPLAY
    ''}";
  };

  environment.systemPackages = with pkgs; [
    stress-ng
    fio
    pciutils
    tmux
    curl
    openssl
    util-linux
    coreutils
    procps
    socat
    wl-clipboard
    # aplay, without PipeWire's ALSA plugin.
    (alsa-utils.override { withPipewireLib = false; })
  ];

  nix.enable = false;
}
