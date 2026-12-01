#!/bin/bash
# requirement: R13.5
# needs: A
# threshold: reports, in a guest with nested_virtualization = true (image from nix/scratch-nested.nix), a minimal inner VM's boot and its CPU, syscall and disk timings under KVM and under TCG, the KVM exits, and the same jobs in the guest itself with nested virtualization on and off
# checkpoint: C9
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"

trap 'restart_default' EXIT

# The inner VM's jobs run in the guest itself: prints `<name> <seconds>` for each.
first_level() {
  # shellcheck disable=SC2016 # the guest's shell expands
  guest 'up() { cut -d " " -f 1 /proc/uptime; }
    job() { name=$1; shift; t=$(up); "$@" >/dev/null 2>&1; echo "$name $(echo "$(up) $t" | awk "{ printf \"%.2f\", \$1 - \$2 }")"; }
    job cpu sh -c "head -c 512M /dev/zero | sha256sum"
    job syscalls dd if=/dev/zero of=/dev/null bs=1 count=500000
    job fork sh -c "for i in \$(seq 1000); do /run/current-system/sw/bin/true; done"' | tr '\n' ' '
}
ssh_round_trip() {
  local runs=()
  for _ in 1 2 3 4 5; do runs+=("$(elapsed guest true)"); done
  printf '%s\n' "${runs[@]}" | sort -n | sed -n 3p
}

echo "nested off: $(first_level) ssh $(ssh_round_trip)"
stop
configure nested_virtualization true
start
echo "nested on: $(first_level) ssh $(ssh_round_trip)"
guest "dmesg | grep -i -E 'kvm|arch_timer|VHE|EL2|hyp|GICv3 features'"
kvm=$(guest inner-bench kvm)
echo "inner kvm: $kvm"
echo "inner tcg: $(guest inner-bench tcg)"
for variant in '-smp 1' '-smp 4'; do
  # shellcheck disable=SC2086 # a variant is several arguments
  echo "inner kvm $variant: $(guest inner-bench kvm $variant)"
done
measured "$(echo "$kvm" | tr '\n' ' ')"
