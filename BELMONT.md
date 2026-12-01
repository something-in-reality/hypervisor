# What belmont keeps and deletes

The handover list: what belmont does per guest once it starts guests with `hypervisor`, and what it
can delete as each checkpoint lands. Paths are in belmont's repository. Nothing here has been
changed in belmont.

## The interface belmont needs

Per guest on a Mac:

1. **One file**, `<name>.toml`, written atomically (write beside it, rename). Writing it is the
   whole apply; the running hypervisor picks it up within 2 s.

   ```toml
   name = "dev"
   directory = "/var/lib/belmont/guests/dev"   # where disk.raw already is
   disk_size = "200GiB"
   memory = "14GiB"
   home = "dyl"

   [[share]]
   path = "/Users/dyl/code"
   ```

2. **One launchd agent** (an agent in the owner's login session, not a daemon):
   `Program` = `~/Applications/Hypervisor.app/Contents/MacOS/hypervisor`, arguments `run <file>`,
   `RunAtLoad`, `KeepAlive.PathState.<directory>/disk.raw`, `ExitTimeOut` 120,
   `StandardErrorPath` `<directory>/hypervisor.log`.
3. **In the guest's NixOS configuration**: import `hypervisor.nixosModules.guest` and set
   `hypervisor.homes = [ "<user>" ]`.
4. **Optional**: `hypervisor plan <candidate file>` prints `<property> <old> -> <new> live|at
   restart|refused: …`; any `at restart` line is belmont's "restarts guest `<name>`".
5. **Once per Mac**: the app installed and signed with the owner's certificate
   (`nix run .#install`), see README.

belmont hands over: name, directory, disk size, memory, shares, home user. The hypervisor derives
the rest (cores, memory ceiling, MAC, share tags, EFI variables, machine identifier, the balloon's
target, whether to restore).

## Deletable when C1 lands (parity, ssh and the home over vsock)

- `nix/darwin/guests.nix`: the whole launchd script: `address`, `attached`, `detach`, `attach`,
  `truncate`, the vfkit command line, the `stop` trap and the wait loop; the `mac` and `leased`
  functions; the `vfkit`, `curl` and `coreutils` runtime inputs; the `vfkit.sock` and `vfkit.log`
  files. What remains of the file is items 1 and 2 above and the directory's creation.
- `nix/nixos/homes.nix`: all of it (Samba, the `_gateway` host rule, firewall port 445). The guest
  module serves the home on loopback, reached over vsock.
- The DHCP lease lookup and every use of the guest's NAT address on the Mac.
- `belmont exec <guest>` from the Mac need not ride the daemon: `ssh -o ProxyCommand='nc -U
  <directory>/ssh.sock' <user>@<guest>` reaches the guest's own sshd (a systemd socket unit), so a
  daemon restart ends no terminal, and nothing dials the Mac from the guest.
- Stays until C8: `nix/shares.nix`'s `tag` and the virtiofs mounts in `nix/nixos/configuration.nix`
  (the hypervisor derives the same tags, so they keep working).

## Deletable when C3 lands (memory and live changes)

- A change of a guest's `memory` no longer restarts it: belmont writes the file. Any code that
  restarts or re-creates the launchd job for a memory change goes.
- `memory` becomes a limit, not a reservation; a declaration can state the guest's real need.

## Deletable when C4 lands (saved state)

- Nothing more in belmont; a Mac switch that restarts the agent now keeps the guest's session.
  `ExitTimeOut` 120 stays (a save takes seconds; a hardware change still shuts the guest down).

## Deletable when C8 lands (shares, after the headless set)

- `nix/shares.nix`'s `tag`, the `fileSystems` virtiofs entries and the tmpfiles parents in
  `nix/nixos/configuration.nix`; the guest module mounts shares at their paths.
