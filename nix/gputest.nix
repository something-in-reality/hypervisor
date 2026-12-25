# The test guest on the Mac (`crates/gputest`, and runs by hand): `scratch.local`, whose root logs in with
# an empty password on the console and over ssh, and a user `scratch` whose niri starts at boot, with a
# terminal, Firefox and the guest's side of the checks. The checks' pages, suites and baselines are copied
# in by `gputest` at each run.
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

  # A program of `guest/<name>.c` on surfaceless EGL and GLES: `upload`, texture uploads with
  # pixel-store parameters read back and compared; `scenes`, still scenes read back to files.
  program =
    name:
    pkgs.runCommandCC "gputest-${name}" { buildInputs = [ pkgs.libGL ]; } ''
      mkdir -p $out/bin
      $CC -O2 -Wall -o $out/bin/gputest-${name} ${../crates/gputest/guest + "/${name}.c"} -lEGL -lGLESv2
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

  # The initrd's drivers for the virtio disk and the virtio console.
  boot.initrd.availableKernelModules = [
    "virtio_pci"
    "virtio_blk"
    "virtio_console"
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
  # Avahi takes its own query for a conflict, and the guest becomes `scratch-2.local`, if an address goes
  # while it claims the name (avahi/avahi#117), as the link-local IPv6 address does at the start.
  services.avahi = {
    enable = true;
    settings = {
      server.use-ipv6 = false;
      publish = {
        disable-publishing = false;
        publish-addresses = true;
        publish-aaaa-on-ipv4 = false;
      };
    };
  };

  users.users.scratch = {
    isNormalUser = true;
    uid = 1000;
    home = "/home/scratch";
  };

  # Linux 7.2 and later align blobs to the device's `blob_alignment`: the Mac's 16 KiB pages.
  boot.kernelPackages = pkgs.linuxPackages_latest;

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

  services.greetd = {
    enable = true;
    settings.default_session = {
      command = "niri-session";
      user = "scratch";
    };
  };

  environment.systemPackages = [
    (program "upload")
    (program "scenes")
    pkgs.vulkan-cts
    pkgs.deqp-runner
    pkgs.fio
    pkgs.foot
    pkgs.firefox
    # For runs by hand: eglinfo, vulkaninfo, wayland-info, wl-copy and wl-paste.
    pkgs.mesa-demos
    pkgs.vulkan-tools
    pkgs.wayland-utils
    pkgs.wl-clipboard
  ];
  # dEQP-VK's case lists, which suites name.
  environment.etc."gputest/vk-default".source = "${pkgs.vulkan-cts}/vk-default";

  nix.enable = false;
}
