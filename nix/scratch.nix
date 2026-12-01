# The scratch guest the harness boots: root with an empty password on the serial console and on
# vsock sshd, the user `scratch` whose home the Mac mounts, and the tools the checks run.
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

  # root logs in with an empty password on the console and through vsock sshd. The firewall stays
  # on and keeps TCP port 22 closed.
  users.mutableUsers = false;
  users.users.root.hashedPassword = "";
  services.openssh = {
    openFirewall = false;
    settings = {
      PermitRootLogin = "yes";
      PermitEmptyPasswords = "yes";
    };
  };
  security.pam.services.sshd.allowNullPassword = true;

  users.users.scratch = {
    isNormalUser = true;
    uid = 1000;
    home = "/home/scratch";
  };
  hypervisor.home = "scratch";

  # The stand-in for belmont's own service, which a check restarts.
  systemd.services.belmont = {
    description = "Stand-in for belmont";
    wantedBy = [ "multi-user.target" ];
    serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
  };

  # An HTTP responder on vsock port 8080, which the forward check reaches from the Mac.
  systemd.sockets.scratch-http = {
    wantedBy = [ "sockets.target" ];
    listenStreams = [ "vsock::8080" ];
    socketConfig.Accept = true;
  };
  systemd.services."scratch-http@" = {
    serviceConfig = {
      ExecStart = pkgs.writeShellScript "scratch-http" ''
        read -r _
        printf 'HTTP/1.0 200 OK\r\nContent-Length: 8\r\n\r\nscratch\n'
      '';
      StandardInput = "socket";
      StandardOutput = "socket";
    };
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
    # aplay, without PipeWire's ALSA plugin.
    (alsa-utils.override { withPipewireLib = false; })
    # GNU hello built for x86_64-linux, which runs through Rosetta.
    (import pkgs.path { system = "x86_64-linux"; }).hello
  ];

  nix.enable = false;
}
