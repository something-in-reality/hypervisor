# hypervisor

A Mac app that runs a Linux guest and shows it in ordinary windows, for people who live in the guest.
It is built on Apple's Virtualization.framework, written in Rust and packaged with Nix. It needs an
Apple silicon Mac with macOS 27.

The guest is an ordinary Linux machine: it boots any disk that boots by UEFI, and has the Mac's cores
less two, a network behind the Mac's, sound, OpenGL and Vulkan on the Mac's GPU, and `/dev/kvm` where the
Mac can give it. With the NixOS module it also has the Mac's clipboard, battery and clock.

## Using it

Open Hypervisor, or click its icon in the Dock: the guest that ran last boots if it is off, and its display
opens. A display is a Mac window, with the Mac's full screen. **New Display** opens another, which the guest
sees as another monitor. Closing a window unplugs that display, and the guest runs on. Quitting the app powers
the guest off, as logging out and shutting the Mac down do.

While a display's window is in front, every key is the guest's; for the keys that macOS keeps for itself, such
as Command-Tab, the app asks for Accessibility once. The one exception is macOS's shortcut for full screen,
**Control-Command-F**: it enters full screen and leaves it. The trackpad's gestures and the hot corners stay
the Mac's.

A guest runs in a process of its own, so a second one has a second icon in the Dock, and each icon then
bears its guest's name. The icon's menu and the menu **Guest** list every guest, with a check mark if it runs.
Choosing one shows it, and starts it first if it is off.

## A guest

A guest is a directory of `~/.hypervisor` with two files, and its name is the directory's: lowercase
letters, digits and `-`.

- `disk.raw`: a raw image of a disk that boots by UEFI.
- `config.toml`: every key may be left out.

  ```toml
  memory = "12GiB"      # the Mac's less 2 GiB
  disk_size = "200GiB"  # the disk grows to this at a start
  sound = { output = true, input = false }  # `input` is the microphone
  nested_virtualization = false  # /dev/kvm in the guest, from an M3 on; its threads wake more slowly
  ```

The app reads the file at each boot. It ignores a key that it does not know, and names it in
`hypervisor.log`, which is beside the file with the serial console's `console.log`.

`disk.raw` takes space on the Mac as the guest writes to it, and does not give it back. With less than 4 GiB
free on the Mac the guest is paused, with a message, and it goes on once 5 GiB are free.

A guest's window takes keys once the guest has booted. If it does not get that far, its serial console takes
them, from a terminal of the Mac. What you type shows there, a password too:

```sh
(echo '"console"'; cat) | nc -U ~/.hypervisor/work/control.sock
```

## From a program

A program makes a guest by writing that directory, with `config.toml` last, and removes one by stopping
it and deleting the directory. Nothing else in the directory is an interface. It drives a guest with the
command, `~/Applications/Hypervisor.app/Contents/MacOS/hypervisor`, run as the user whose guest it is
while they are logged in:

| Command | |
|---|---|
| `start <guest>` | Returns once the guest's machine has run for 2 s. It opens no window and leaves the focus where it is. |
| `stop <guest>` | Powers the guest off and returns once it is. After 45 s its power is cut. |
| `list --json` | Prints every guest. |

`start` of a guest that runs and `stop` of one that is off succeed and do nothing. `start` refuses a file
that does not read, a missing disk, and more memory than the Mac can give. It also fails if another machine
runs the disk, and if nothing on the disk boots. A command that fails exits with 1 and says why in one line
on standard error, `error: …`.

```json
{"directory": "/Users/a/.hypervisor",
 "guests": [{"name": "work", "running": true, "changed": false,
             "memory": "12GiB", "disk_size": null, "sound": {"output": true, "input": false},
             "nested_virtualization": false}]}
```

`changed` says that the file was written since the guest started; the guest's next boot reads it.
`HYPERVISOR_HOME` names another directory than `~/.hypervisor`.

## Install

```sh
nix run .#install
```

This makes a signing identity, `~/.hypervisor/identity.pem`, if there is none, and places the app, signed
with it, in `~/Applications`. macOS gives its permissions to the identity, so they outlast a new version.
A running guest is left alone and has the new version at its next start.

With nix-darwin, `darwinModules.default` does the same at each activation, with
`services.hypervisor.enable = true`, and puts `hypervisor` on the PATH. A NixOS guest imports
`nixosModules.guest`.

## Development

CLAUDE.md has the layout, the rules, and how to build, test and run a scratch guest.

Licensed under the [MIT license](LICENSE-MIT).
