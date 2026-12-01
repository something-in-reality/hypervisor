# The scratch guest with QEMU and a minimal inner VM, for measuring KVM inside a guest of the
# hypervisor. `inner-bench <kvm|tcg> [qemu arguments…]` boots the inner VM (the guest's own kernel
# and a busybox initrd, direct boot) and prints, each with the seconds since QEMU started: the
# inner kernel's first console line, the start of its init (with the inner uptime), then the
# seconds by the inner clock a CPU, a 2 s sleep, a syscall and a disk job took; then the outer
# kernel's KVM exit counters that changed over the run.
{
  config,
  pkgs,
  ...
}:
let
  kernel = "${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile}";
  busybox = "${pkgs.busybox}/bin";

  init = pkgs.writeScript "init" ''
    #!${busybox}/sh
    export PATH=${busybox}
    mount -t proc proc /proc
    mount -t devtmpfs dev /dev
    up() { cut -d ' ' -f 1 /proc/uptime; }
    # Prints `inner <name> <seconds>` for the command after the name.
    job() {
      name=$1
      shift
      t=$(up)
      "$@" >/dev/null 2>&1
      echo "inner $name $(echo "$(up) $t" | awk '{ printf "%.2f", $1 - $2 }')"
    }
    echo "inner init $(up)"
    job cpu sh -c 'dd if=/dev/zero bs=1M count=512 | sha256sum'
    job sleep sleep 2
    job syscalls dd if=/dev/zero of=/dev/null bs=1 count=500000
    job write dd if=/dev/zero of=/dev/vda bs=1M count=256 oflag=direct
    job read dd if=/dev/vda of=/dev/null bs=1M count=256 iflag=direct
    poweroff -f
  '';

  initrd = pkgs.makeInitrd {
    contents = [
      {
        object = init;
        symlink = "/init";
      }
    ];
  };

  inner-bench = pkgs.writeShellApplication {
    name = "inner-bench";
    runtimeInputs = [
      pkgs.qemu_kvm
      pkgs.coreutils
      pkgs.gawk
      pkgs.gnugrep
    ];
    text = ''
      accel=$1
      shift
      cpu=host
      if [ "$accel" = tcg ]; then cpu=max; fi
      truncate -s 512M /tmp/inner.raw
      counters() { grep -r . /sys/kernel/debug/kvm/ --include='*exit*' --include='halt_*' 2>/dev/null | grep -v '/[0-9]' | sort || true; }
      before=$(counters)
      start=$(date +%s.%N)
      timeout 300 qemu-system-aarch64 -machine virt -accel "$accel" -cpu "$cpu" -smp 2 -m 512 \
        -nographic -no-reboot -kernel ${kernel} -initrd ${initrd}/initrd \
        -append "console=ttyAMA0 panic=-1" \
        -drive file=/tmp/inner.raw,if=none,id=disk,format=raw,cache=none \
        -device virtio-blk-pci,drive=disk "$@" </dev/null |
        awk -v start="$start" 'NR == 1 || /^inner |Run \/init|Freeing unused/ {
          "date +%s.%N" | getline now
          close("date +%s.%N")
          printf "%.2f %s\n", now - start, $0
        }'
      join <(echo "$before" | tr ':' ' ') <(counters | tr ':' ' ') |
        awk '$3 != $2 { sub(".*/", "", $1); printf "kvm %s %d\n", $1, $3 - $2 }'
      rm -f /tmp/inner.raw
    '';
  };
in
{
  environment.systemPackages = [ inner-bench ];
}
