# hypervisor

A program that runs Linux guests on a Mac, for one person who lives in them. The Mac is the host
underneath; a guest is where the work, the windows, the sound and the files are. It is built on
Apple's Virtualization.framework (macOS 27), written in Rust, packaged with Nix, and signed with a
certificate the owner holds, so macOS permissions are granted once and survive releases.

Each guest is one configuration file and one process, and guests are peers: two can run side by
side. The owner logs in to macOS and is in the guest seconds later, where he left it.

## What living in the guest means

Each item below is a numbered requirement with an acceptance check in [SPEC.md](SPEC.md).

- **Reach**: ssh in milliseconds over a direct host↔guest socket (virtio-vsock), independent of
  anything else running in the guest and of the network; a serial console when the session is down.
- **Home**: the guest's home appears on the Mac at `~/<name>` while the guest runs. Working files live
  there, on the guest's disk.
- **Memory**: a guest grows to its limit, near the whole Mac, and gives back what it does not use;
  two guests share the Mac by rule.
- **Display**: a full-screen niri session at the panel's resolution, scale and refresh rate, with GPU
  acceleration and more than one display.
- **Keyboard and trackpad**: every key, including Command, and trackpad gestures as gestures.
- **Sound**: the Mac's speakers and microphone, with latency low enough for voice input.
- **Clipboard**: text, images and files in both directions.
- **Continuity**: configuration changes apply live where the platform allows it; stopping saves the
  machine, so hypervisor upgrades and Mac restarts keep the session.
- **The rest**: a disk close to the Mac's SSD speed that shrinks after deletes; shared Mac folders at
  the same path; correct time after sleep; battery state; notifications; ports reachable from the
  LAN; Rosetta; KVM inside the guest; the camera.

## How it is used

One TOML file per guest (schema in SPEC.md):

```toml
name = "work"
memory = "16GiB"
home = "dyl"

[[share]]
path = "/Users/dyl/Downloads"

[[forward]]
guest = 22
listen = "unix"
```

Three commands:

```sh
hypervisor run work.toml       # run the guest; the launchd agent's command. Re-reads the file on change.
hypervisor plan work.toml      # for a candidate file: per property, live, at restart, or refused
hypervisor console work.toml   # the guest's serial console
```

ssh goes through the forwarded socket:
`ssh -o ProxyCommand='nc -U "<directory>/forward/22.sock"' work`.

## Boundaries

**With belmont.**
- The hypervisor knows nothing of belmont.
- belmont, per guest:
  - writes the configuration file, which is how it applies a change;
  - runs one launchd agent with `hypervisor run`;
  - installs and signs the app with the owner's key;
  - asks `hypervisor plan` whether a change restarts the guest;
  - imports the guest module into the guest's NixOS configuration.
- This replaces belmont's vfkit launchd script, its lease lookup and its SMB mount. vfkit stays the
  fallback until the switch: the first guest, `dev`, boots unchanged.

**With macOS.**
- The hypervisor is a launchd agent in the owner's login session, where windows, sound and
  permission prompts live.
- It changes no system settings.
- It uses only public Virtualization.framework and AppKit APIs.
- Reaching a guest uses no network, so it never triggers the Local Network prompt.

## Files

- [SPEC.md](SPEC.md): the requirements, decisions, architecture and checkpoints.
- [EVIDENCE.md](EVIDENCE.md): the SDK facts and probe results they rest on.

Status: specification only.
