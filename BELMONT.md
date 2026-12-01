# What belmont keeps and deletes

The handover list: what belmont does per guest once it starts guests with `hypervisor`, and what it
can delete as each checkpoint lands. Paths are in belmont's repository. Nothing here has been
changed in belmont.

## The interface belmont needs

Per guest on a Mac:

1. **One file**, `<name>.toml`, written atomically (write beside it, rename). Writing it is the
   whole apply; the running hypervisor picks it up within 2 s. `name` is the guest's host name.

   ```toml
   name = "dev"
   directory = "/var/lib/belmont/guests/dev"   # where disk.raw already is
   disk_size = "200GiB"
   memory = "12GiB"
   home = true

   [[share]]
   path = "/Users/dyl/code"
   ```

2. **One launchd agent** (an agent in the owner's login session, not a daemon):
   `Program` = `~/Applications/Hypervisor.app/Contents/MacOS/hypervisor`, arguments `run <file>`,
   `RunAtLoad`, `KeepAlive.PathState.<directory>/disk.raw`, `ExitTimeOut` 120,
   `StandardErrorPath` `<directory>/hypervisor.log`.
3. **In the guest's NixOS configuration**: import `hypervisor.nixosModules.guest` and set
   `hypervisor.home = "<user>"`. The module gives the guest sshd on vsock port 22, so the guest's
   users need the Mac's ssh key in `authorizedKeys` (belmont derives its keys already).
4. **ssh on the Mac**, in place of the relay:

   ```
   Host dev
     ProxyCommand ~/Applications/Hypervisor.app/Contents/MacOS/hypervisor connect <file>
     Ciphers aes128-gcm@openssh.com
     ServerAliveInterval 15
   ```

   `ServerAliveInterval` ends a session to a guest that panicked or was reset; a vsock connection
   to it does not close by itself.
5. **Optional**: `hypervisor plan <candidate file>` prints `<property> <old> -> <new> live|at
   restart|refused: …`; any `at restart` line is belmont's "restarts guest `<name>`".
6. **Once per Mac**: the app installed and signed with the owner's certificate
   (`nix run .#install`), see README.

belmont hands over: name, directory, disk size, memory, shares, whether the home is mounted. The
hypervisor derives the rest (cores less two, MAC, share tags, EFI variables, machine identifier,
the balloon's target, whether to restore). Without the guest module a guest still boots and is
reached as today (same MAC, same lease, same share tags); it only lacks ssh over vsock, the home
mount and memory reclaim.

## Deletable when C1 lands (parity, ssh and the home over vsock)

- `nix/darwin/guests.nix`: the whole launchd script: `address`, `attached`, `detach`, `attach`,
  `truncate`, the vfkit command line, the `stop` trap and the wait loop; the `mac` and `leased`
  functions; the `vfkit`, `curl` and `coreutils` runtime inputs; the `vfkit.sock` and `vfkit.log`
  files. What remains of the file is items 1 and 2 above and the directory's creation.
- `nix/nixos/homes.nix`: all of it (Samba, the `_gateway` host rule, firewall port 445). The guest
  module serves the home on loopback, reached over vsock.
- The DHCP lease lookup and every use of the guest's NAT address on the Mac.
- `belmont exec <guest>` from the Mac need not ride the daemon: `hypervisor connect` reaches the
  guest's own sshd (a systemd socket unit), so a daemon restart ends no terminal, and nothing
  dials the Mac from the guest. (Reaching the Mac from the guest stays belmont's.)
- The per-guest core count (belmont's "every core but two") and the system-level directory
  creation, if the directory moves into the owner's home.
- Stays until C8: `nix/shares.nix`'s `tag` and the virtiofs mounts in `nix/nixos/configuration.nix`
  (the hypervisor derives the same tags, so they keep working).

## Deletable when C3 lands (memory and live changes)

- A change of configuration is a file write: belmont no longer re-creates the launchd job.
  Lowering `memory` and toggling `home` apply live; raising `memory`, shares, sound and the disk
  size apply at the next start, which `hypervisor plan` says before anything is written.
- `memory` is the machine's size, and what the guest frees returns to the Mac, so a declaration
  can give the guest more than the Mac could spare under vfkit.

## Deletable when C4 lands (saved state)

- Nothing more in belmont; a Mac switch that restarts the agent now keeps the guest's session.
  `ExitTimeOut` 120 stays (a save takes seconds; a hardware change still shuts the guest down).

## Deletable when C8 lands (shares, after the headless set)

- `nix/shares.nix`'s `tag`, the `fileSystems` virtiofs entries and the tmpfiles parents in
  `nix/nixos/configuration.nix`; the guest module mounts shares at their paths.
