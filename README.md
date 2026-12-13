# hypervisor

A program that runs Linux guests on a Mac, for one person who lives in them. The Mac is the host
underneath; a guest is where the work, the windows, the sound and the files are. It is built on
Apple's Virtualization.framework (macOS 27), written in Rust, packaged with Nix, and signed with a
certificate the owner holds, so macOS permissions are granted once and survive releases.

Each guest is one configuration file and one process, and guests are peers: two can run side by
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

One TOML file per guest (the keys are `Config`'s rustdoc; CLAUDE.md's "Interface" lists them):

```toml
name = "work"
memory = "12GiB"
home = true

[[share]]
path = "/Users/dyl/Downloads"
```

`run` and `plan` take the file; the others name a running guest:

```sh
hypervisor run                 # run every guest of ~/Library/Application Support/hypervisor; the launchd agent's command
hypervisor run work.toml       # run one guest. Re-reads the file on change.
hypervisor plan work.toml      # for a candidate file: per property, live, at restart, or refused
hypervisor list                # the running guests and their open displays
hypervisor display work        # open a display in a new window; also `close <n>`
hypervisor console work        # the guest's serial console; Control-] detaches
hypervisor connect work        # join standard input and output to the guest's sshd
```

ssh reaches the guest's own sshd over virtio-vsock:

```
Host work
  ProxyCommand ~/Applications/Hypervisor.app/Contents/MacOS/hypervisor connect work
  Ciphers aes128-gcm@openssh.com
  ServerAliveInterval 15
```

The machine has the Mac's cores less two and its `memory`, which a change to the file sets live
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

That creates the signing identity (a self-signed certificate and its key, in files under
`~/Library/Application Support/hypervisor/identity/`) when it is missing, and places
`~/Applications/Hypervisor.app` signed with it, so that every later build has the same designated
requirement and macOS permissions are granted once. With nix-darwin, `darwinModules.host` does
that at each activation, puts `hypervisor` on the PATH and runs the one launchd agent,
`hypervisor run`, which runs each `<name>.toml` beside its `<name>/disk.raw` in
`~/Library/Application Support/hypervisor`. The guest imports `nixosModules.guest` (sshd, the agent,
the home export and, in a Wayland session, the clipboard and the displays' layout, each on
virtio-vsock); its first normal user's home is the one shared.

## Development

CLAUDE.md has the layout, the invariants, and how to build, test and run a scratch guest.

## Boundaries

**With locket.**
- The hypervisor knows nothing of locket.
- locket:
  - per guest, writes the configuration file and the disk in the hypervisor's directory, which
    is how it makes, changes and deletes a guest;
  - imports `darwinModules.host` into the Mac: the app, installed and signed with the owner's
    key, and the one agent;
  - imports the guest module into the guest's NixOS configuration.

**With macOS.**
- The hypervisor is a launchd agent in the owner's login session, where windows, sound and
  permission prompts live.
- It changes no system settings.
- It uses only public Virtualization.framework and AppKit APIs.
- Reaching a guest uses no network, so it never triggers the Local Network prompt.

CLAUDE.md's "Interface" is what locket builds against.

Not implemented: space the guest frees returning to the Mac (the guest sends its disk no
discards), shares changed without a restart, mounting shares at their Mac paths in the guest, and
the camera.

Licensed under the [MIT license](LICENSE-MIT).
