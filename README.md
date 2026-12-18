# hypervisor

A program that runs Linux guests on a Mac, for one person who lives in them. The Mac is the host
underneath; a guest is where the work, the windows, the sound and the files are. It is built on
Apple's Virtualization.framework (macOS 27), written in Rust, packaged with Nix, and signed with a
certificate the owner holds, so macOS permissions are granted once and survive releases.

Each guest is one directory, one launchd agent and one process, and guests are peers: two can run side by
side. The owner logs in to macOS and is in the guest seconds later.

## What living in the guest means

- **Reach**: ssh in milliseconds over a direct host↔guest socket (virtio-vsock), independent of
  anything else running in the guest and of the network; a serial console when the session is down.
- **Home**: the guest's home appears on the Mac at `~/<name>`, labelled with the guest's name, while
  the guest runs. Working files live there, on the guest's disk.
- **Memory**: a guest has its configured memory as its limit, changed live; memory it has touched
  stays the guest's until it stops. Running guests share the Mac's memory by rule, and macOS keeps
  two cores and 2 GiB.
- **Display**: up to sixteen displays per guest, each an ordinary Mac window opened and closed
  while the guest runs, its mode the window's size at its screen's scale and refresh rate, with
  GPU acceleration; macOS's full screen makes one a full-screen session.
- **Keyboard and pointer**: every key, including Command; the Mac's own cursor is the guest's
  pointer, with the guest's cursor shapes, and scrolls as it does on the Mac.
- **Sound**: the Mac's speakers and microphone, with latency low enough for voice input.
- **Clipboard**: text, images and files in both directions.
- **Continuity**: configuration changes apply live where the platform allows it; replacing the app
  leaves running guests alone.
- **The rest**: a disk close to the Mac's SSD speed; shared Mac folders; USB disk images; correct
  time after sleep; battery state; notifications; ports reachable from the Mac and the LAN;
  Rosetta; KVM inside the guest.

## How it is used

A guest is defined with `apply`, whose arguments are its whole definition (the home and sound
are offered by default, as the display is; `--no-home`, `--no-sound` withhold them); the rest
name it:

```sh
hypervisor apply work --memory 12GiB --disk 100GiB --image disk.raw   # define and start
hypervisor apply dev --image base.raw.zst --credential host=host.cred   # zstd; a credential on the ESP
hypervisor apply work --memory 16GiB --disk 100GiB   # change: prints what applies live, what at restart
hypervisor plan work --memory 8GiB --disk 100GiB --no-sound   # the same, without applying it
hypervisor list                # every guest: running or stopped, memory, disk, displays, labels
hypervisor display work        # open a display in a new window; also `close <n>`
hypervisor console work        # the guest's serial console; Control-] detaches
hypervisor connect work        # join standard input and output to the guest's sshd
hypervisor delete work         # stop it and remove it, disk included
```

Each guest is a directory of `~/.hypervisor` and one launchd agent of yours,
`local.hypervisor.guest.<name>`, which runs `hypervisor run <name>`: it starts the guest at
login and again whenever it stops. `--json` on `apply`, `plan` and `list` is for programs;
`--label key=value` records who owns a guest, and `list` shows it. `--image` is raw or compressed
with zstd; `--credential name=file` writes that file to `/loader/credentials/<name>.cred` on the
new disk's EFI system partition, where systemd finds it at the first boot. CLAUDE.md's
"Interface" is the whole of it.

ssh reaches the guest's own sshd over virtio-vsock:

```
Host work
  ProxyCommand ~/Applications/Hypervisor.app/Contents/MacOS/hypervisor connect work
  Ciphers aes128-gcm@openssh.com
  ServerAliveInterval 15
```

The machine has the Mac's cores less two and its `--memory`, which a later `apply` sets live
through a memory balloon; that is the guest's limit, and memory the guest has touched is not
returned to the Mac. Stopping (`SIGTERM`) unmounts the guest's home and powers the guest off; the
next `run` boots it.

## History

The guest records its CPU, memory, swap, disk and network each minute, kept seven days. `sar`
reads it: `sar -u` CPU, `sar -r` memory, `sar -S` swap, `sar -d -p` disks, `sar -n DEV` network;
`-s 14:00:00 -e 15:00:00` for a span, `-f /var/log/sa/saDD` for an earlier day.

## Install

```sh
nix run .#install
```

That creates the signing identity (a self-signed certificate and its key, in one file,
`~/.hypervisor/identity.pem`) when it is missing, and places `~/Applications/Hypervisor.app`
signed with it, so that every later build has the same designated requirement and macOS
permissions are granted once.

With nix-darwin, import `darwinModules.default`:

```nix
services.hypervisor = {
  enable = true;
  guests.work = {
    memory = "12GiB";
    disk = "100GiB";
    image = "${work.config.system.build.image}/disk.raw";
    credentials.host = "/run/secrets/work.cred";   # read as root, only when the disk is made
  };
};
```

Each activation installs and signs the app, puts `hypervisor` on the PATH and applies each
declared guest. The guest imports `nixosModules.guest` (sshd, the agent, the home export and, in
a Wayland session, the clipboard and the displays' layout, each on virtio-vsock); its options,
`hypervisor.home`, `hypervisor.ssh.enable` and `hypervisor.sound.enable`, default to the first
normal user's home exported, sshd on vsock, and sound.

## Development

CLAUDE.md has the layout, the invariants, and how to build, test and run a scratch guest.

## Boundaries

**With locket.**
- The hypervisor knows nothing of locket.
- locket declares a Mac's guests in its nix-darwin configuration (`services.hypervisor.guests`),
  a new guest's identity as a systemd credential (`credentials`); it writes none of the
  hypervisor's files.
- locket imports `darwinModules.default` into the Mac and the guest module into the guest.

**With macOS.**
- Each guest is a launchd agent in the owner's login session, where windows, sound and
  permission prompts live.
- It changes no system settings.
- It uses only public Virtualization.framework and AppKit APIs.
- Reaching a guest uses no network, so it never triggers the Local Network prompt.

CLAUDE.md's "Interface" is what locket builds against.

Not implemented: space the guest frees returning to the Mac (the guest sends its disk no
discards), shares changed without a restart, mounting shares at their Mac paths in the guest, and
the camera.

Licensed under the [MIT license](LICENSE-MIT).
