# hypervisor

A program for one Mac that runs one Linux guest the owner lives in. The Mac is reduced to the host
underneath; the guest is where the work, the windows, the sound and the files are. It is built on
Apple's Virtualization.framework (macOS 27), written in Rust, packaged with Nix, and signed with an
identity that stays the same from release to release.

It is for one person: a Rust and Nix user who works entirely inside a NixOS guest (`dev`,
aarch64-linux) on an Apple-silicon Mac, and who wants that guest to feel like the machine itself.

## What "living in the guest" means

Each of these must feel as if the guest were running on the hardware directly. SPEC.md gives each
one a numbered requirement and an acceptance check.

- **Reach**: the guest is reached from the Mac in milliseconds over a direct host-to-guest socket
  (virtio-vsock), and through a serial console when the graphical session is down.
- **Memory**: the guest can use nearly all of the Mac's memory, and gives back what it does not
  use, with no restart.
- **Display**: a full-screen graphical session (niri, a Wayland compositor) at the Mac's native
  resolution and scale, later with GPU acceleration and more than one display.
- **Keyboard and trackpad**: every key, including Command, reaches the guest; trackpad gestures work
  as gestures; key remapping is done in the guest.
- **Sound**: the Mac's speakers and microphone in the guest, with low enough latency for voice input.
- **Clipboard**: text, images and files copy and paste in both directions.
- **Disk**: the guest's own disk performs close to the Mac's SSD, and its image file shrinks when
  the guest deletes data.
- **Shared folders**: chosen Mac folders appear in the guest at the same path as on the Mac, and can
  be added or removed while the guest runs.
- **Continuity**: configuration changes apply to the running guest where the platform allows it;
  stopping the hypervisor saves the whole machine state, so upgrading the hypervisor or rebooting
  the Mac does not end the guest's sessions.
- **The rest**: correct time after sleep, the Mac's battery state, notifications, network ports
  reachable from the LAN, Rosetta for x86-64 binaries, KVM inside the guest, the camera, USB
  devices, disk snapshots.

## How it is used

The hypervisor takes one file, a TOML configuration that describes one machine (schema in
SPEC.md, "Configuration"):

```toml
name = "dev"
disk = "/var/lib/belmont/guests/dev/disk.raw"
memory = "16GiB"

[[share]]
path = "/Users/dyl/Downloads"

[[forward]]
guest = 22
listen = "unix"
```

It has four commands:

```sh
hypervisor run dev.toml       # run the machine (as a launchd agent); restores saved state if any
hypervisor plan dev.toml      # show, per changed property: applied live, at next start, or refused
hypervisor apply dev.toml     # make the running machine match the file, and print the same answers
hypervisor console dev.toml   # attach to the guest's serial console
```

`ssh` reaches the guest through the forwarded socket, for example
`ssh -o ProxyCommand='nc -U "%d/Library/Application Support/hypervisor/dev/forward/22.sock"' dev`.

The guest side is a NixOS module from this repository's flake. It adds a small agent (clipboard,
memory reports, time after wake, battery state, notifications, shared-folder mounts) and the kernel
modules and settings the devices need.

## Boundaries

**With belmont.** The hypervisor knows nothing of belmont. belmont writes the configuration file from
its declaration, installs and signs the application with the owner's key, runs it as a launchd
agent in place of today's vfkit daemon, calls `hypervisor plan` and `hypervisor apply` from its own
plan and apply, and imports the guest module into the guest's NixOS configuration. Until that
switch, vfkit remains the fallback: the hypervisor boots the same disk unchanged.

**With macOS.** The hypervisor runs as a launchd agent in the owner's login session, because windows,
sound and permission prompts exist only there; the guest therefore runs while the owner is logged
in. It changes no system settings. It asks for the permissions it needs (microphone, camera,
pasteboard, folders, notifications) under one bundle identifier and one signing certificate, so
each is granted once. It uses only public Virtualization.framework, vmnet and AppKit APIs.

## Status

Specification only. SPEC.md is the contract the implementation is built and checked against,
checkpoint by checkpoint.
