# hypervisor

A program that runs Linux guests on a Mac, for one person who lives in them. The Mac is the host
underneath; a guest is where the work, the windows, the sound and the files are. It is built on
Apple's Virtualization.framework (macOS 27), written in Rust, packaged with Nix, and signed with a
certificate the owner holds, so macOS permissions are granted once and survive releases.

Each guest is one configuration file and one process, and guests are peers: two can run side by
side. The owner logs in to macOS and is in the guest seconds later, where he left it.

## What living in the guest means

- **Reach**: ssh in milliseconds over a direct host↔guest socket (virtio-vsock), independent of
  anything else running in the guest and of the network; a serial console when the session is down.
- **Home**: the guest's home appears on the Mac at `~/<name>`, labelled with the guest's name, while
  the guest runs. Working files live there, on the guest's disk.
- **Memory**: a guest has its configured memory as its limit, changed live; memory it has touched
  stays the guest's until it stops. Running guests share the Mac's memory by rule, and macOS keeps
  two cores and 2 GiB.
- **Display**: a full-screen niri session at the panel's resolution, scale and refresh rate, with GPU
  acceleration and more than one display.
- **Keyboard and pointer**: every key, including Command; the Mac's own cursor is the guest's
  pointer, with the guest's cursor shapes, and scrolls as it does on the Mac.
- **Sound**: the Mac's speakers and microphone, with latency low enough for voice input.
- **Clipboard**: text, images and files in both directions.
- **Continuity**: configuration changes apply live where the platform allows it; stopping saves the
  machine, so hypervisor upgrades and Mac restarts keep the session.
- **The rest**: a disk close to the Mac's SSD speed; shared Mac folders; USB disk images; correct
  time after sleep; battery state; notifications; ports reachable from the Mac and the LAN;
  Rosetta; KVM inside the guest.

## How it is used

One TOML file per guest (the keys are `Config`'s rustdoc; BELMONT.md lists them):

```toml
name = "work"
memory = "12GiB"
home = true

[[share]]
path = "/Users/dyl/Downloads"
```

Four commands:

```sh
hypervisor run work.toml       # run the guest; the launchd agent's command. Re-reads the file on change.
hypervisor plan work.toml      # for a candidate file: per property, live, at restart, or refused
hypervisor console work.toml   # the guest's serial console; Control-] detaches
hypervisor connect work.toml   # join standard input and output to the guest's sshd
```

ssh reaches the guest's own sshd over virtio-vsock:

```
Host work
  ProxyCommand ~/Applications/Hypervisor.app/Contents/MacOS/hypervisor connect ~/work.toml
  Ciphers aes128-gcm@openssh.com
  ServerAliveInterval 15
```

The machine has the Mac's cores less two and its `memory`, which a change to the file sets live
through a memory balloon; that is the guest's limit, and memory the guest has touched is not
returned to the Mac. Stopping (`SIGTERM`) unmounts the guest's home and saves the machine; the next
`run` restores it.

## History

The guest records its CPU, memory, swap, disk and network each minute, kept seven days. `sar`
reads it: `sar -u` CPU, `sar -r` memory, `sar -S` swap, `sar -d -p` disks, `sar -n DEV` network;
`-s 14:00:00 -e 15:00:00` for a span, `-f /var/log/sa/saDD` for an earlier day.

## Install

```sh
nix run .#install
```

That creates the signing identity (a self-signed certificate and its key, in files under
`~/Library/Application Support/hypervisor/identity/`) when it is missing, and places
`~/Applications/Hypervisor.app` signed with it, so that every later build has the same designated
requirement and macOS permissions are granted once. The guest imports `nixosModules.guest` (sshd,
the agent, the home export and, in a Wayland session, the clipboard, each on virtio-vsock) and sets
`hypervisor.home = "<user>"`.

## Development

CLAUDE.md has the layout, the invariants, and how to build, test and run a scratch guest.

## Boundaries

**With belmont.**
- The hypervisor knows nothing of belmont.
- belmont, per guest:
  - writes the configuration file, which is how it applies a change;
  - runs one launchd agent with `hypervisor run`;
  - installs and signs the app with the owner's key;
  - asks `hypervisor plan` whether a change restarts the guest;
  - imports the guest module into the guest's NixOS configuration.

**With macOS.**
- The hypervisor is a launchd agent in the owner's login session, where windows, sound and
  permission prompts live.
- It changes no system settings.
- It uses only public Virtualization.framework and AppKit APIs.
- Reaching a guest uses no network, so it never triggers the Local Network prompt.

BELMONT.md is what belmont does per guest.

Not implemented: space the guest frees returning to the Mac (the guest sends its disk no
discards), shares changed without a restart, mounting shares at their Mac paths in the guest, and
the camera.

Licensed under the [MIT license](LICENSE-MIT).
