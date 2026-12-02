# What belmont keeps and deletes

> **Pin: `a0eff34` on `main`**, or any later commit of `main` unless a dated line here says the
> interface changed: `github:something-in-reality/hypervisor?rev=<commit>`.
>
> Interface changes since the first draft, newest first:
> - 2026-12-02 19:40: the agent's plist sets `ExitTimeOut = 60`, not no `ExitTimeOut`: an agent
>   without the key gets launchd's default, 5 s (`exit timeout = 5` in `launchctl print`), and a
>   SIGKILL 5 s after SIGTERM cuts the guest's power mid-save. Add `ProcessType = Interactive`.
> - 2026-12-02 18:00 (branch `display`): for a guest with `displays`, hypervisor and guest
>   module move together: the input agent now offers a keyboard and an absolute pointer (the
>   Mac's cursor), and an older agent ignores the pointer. The guest module sets
>   `programs.niri.package` (as a default) to niri with the cursor-plane hot spot patch, built
>   from source once. Nothing changes for a headless guest.
> - 2026-12-02 14:15: one change for belmont's Mac module, and guest module changes. launchd
>   lowers `ExitTimeOut` above 60 to 60 (an agent loaded with 120 prints `exit timeout = 60`, and
>   on 13:18:39 sent SIGKILL 60 s after SIGTERM): drop `ExitTimeOut = 120` from the agent's plist,
>   or set it to 60. The hypervisor ends every stop within 50 s; a guest that cannot power off by
>   then is stopped by force and `hypervisor.log` says `FORCED STOP` and why. How the activation
>   installs the app (copy, `rm -rf`, rename) and writes the file (one rename) leaves the running
>   guest alone; keep both. The guest module now sets `fsck.repair=yes` (a damaged root is repaired
>   in the initrd instead of looping through preen, the emergency shell and `boot.panic_on_fail`),
>   logind's `HandlePowerKey = poweroff` with `PowerKeyIgnoreInhibited`, and stop timeouts of 15 s
>   per unit (20 s for `user@`), all `lib.mkDefault`.
> - 2026-12-02 13:45: **pin the commit that adds this line (`fix(nix): send the disk no discards`), or later, before `dev`'s next system switch.** The guest
>   module no longer enables `fstrim.timer` and sets the disk's discard limit to 0, so the guest
>   sends no discards at all. `dev`'s root reported inode checksum errors 2.5 minutes after its
>   first fstrim (58.9 GiB at 12:58:49) and the guest panicked; discard through
>   Virtualization.framework's virtio-blk is the prime suspect until a check shows it safe. The
>   module now sets `services.fstrim.enable = false` without a priority: a configuration that
>   enables it fails to evaluate rather than trimming. `disk.raw` keeps the blocks the guest frees.
> - 2026-12-02 06:30: no interface change. The guest module enables `fstrim.timer` (hourly,
>   `lib.mkDefault`; util-linux's unit adds up to 100 minutes of random delay), so space the guest
>   frees leaves `disk.raw` within a few hours.
> - 2026-12-02 06:00: no interface change. The disk runs with caching `cached` (the Mac's page
>   cache under `disk.raw`; synchronization stays `full`, so a guest flush still reaches the SSD);
>   a running guest's save restores across the change.
> - 2026-12-02 04:40: the guest module adds a notification server for each user's session bus
>   (`org.freedesktop.Notifications`, D-Bus activated as the user unit `hypervisor-notifications`);
>   the hypervisor shows what it receives as Mac notifications. A guest that also runs mako or dunst
>   has two owners for that name and should drop one. The first notification makes macOS ask
>   whether Hypervisor may show notifications: the owner's click, once per identity.
> - 2026-12-02 04:35: no interface change: the guest module loads `test_power`, and the agent sets
>   its battery (`test_battery`) and adapter (`test_ac`) to the Mac's, so the guest's desktop shows
>   the Mac's battery.
> - 2026-12-02 04:25: no change for belmont. The guest module adds a systemd *user* socket,
>   `hypervisor-session.socket` (vsock port 1026, part of `graphical-session.target`), that carries
>   the clipboard of the user's Wayland session, and the kernel parameter
>   `virtio_snd.msg_timeout_ms=10000`. With `sound = { input = true }` the hypervisor asks macOS for
>   the microphone when it starts.
> - 2026-12-02 04:20: new table `[[usb]]` (`image = "<absolute path>"`, `read_only`, live): a disk
>   image attached to the running guest as USB mass storage, detached when it leaves the file.
> - 2026-12-02 04:15: no interface change, two facts for `home = true`. (1) The mount needs the
>   macOS permission "access files on a network volume", asked once at the first mount under the
>   app's identity (granted on this Mac for the installed app). (2) Until it is granted the mount
>   is cut off after 10 s, logged once, and retried after 60 s and then every 5 minutes; the guest
>   runs meanwhile and SIGTERM is answered. Before this (the commit belmont pins, `41832b0`) a
>   pending prompt blocks the hypervisor's loop: move the pin to `main` at the next apply.
> - 2026-12-02 03:35: new table `[[forward]]` (`guest = <vsock port>`, `listen = "<address>:<port>"`,
>   live): a TCP listener on the Mac whose connections reach a guest service listening on that
>   vsock port (a socket unit with `ListenStream=vsock::<port>`; the guest module's header has the
>   pattern). Nothing listens unless the file asks; `listen` on the Mac's LAN address reaches the
>   guest from the LAN.
> - 2026-12-02 02:30: additions only. New key `displays` (default 0, headless): one Mac window
>   per guest display with the custom GPU, in builds with the `gpu` feature (the installed app
>   has none yet, and refuses the key above 0). The guest module adds `hypervisor-input.socket`
>   (vsock port 1025, `hypervisor-agent input`) and loads `uinput`: the window's keyboard and
>   trackpad. Nothing changes for a headless guest.
> - 2026-12-02 01:30: new key `rosetta = true` (default false, at restart): x86-64 binaries run
>   in the guest through Rosetta when the Mac has it installed (the hypervisor never installs it).
>   The guest module mounts the runtime at `/run/rosetta` and registers it with binfmt_misc by
>   itself when the hypervisor shares it; nothing to set in the guest.
> - 2026-12-02 00:20: no interface change; the hypervisor now holds an idle-sleep assertion while
>   a guest runs, and was exercised as a launchd agent in `gui/<uid>` (start, restart under
>   KeepAlive after `kill -9`, `bootout`). `launchctl bootout` returns before the job has exited
>   (it is saving or shutting the guest down): wait for the label to disappear before reusing the
>   disk.
> - 2026-12-01 23:55: new key `nested_virtualization = true` (default false) gives the guest
>   `/dev/kvm`. **A guest with it is never saved**: on stop it is shut down (up to 90 s) and the
>   next start is a cold boot, because Virtualization.framework restores such a machine into a
>   guest that does not run. `dev` needs it for KVM, so `dev` keeps today's stop behaviour.
> - 2026-12-01 23:10: install is one command, `hypervisor-install` (no `identity` subcommand, no
>   `--key`/`--cert`); it creates the identity when missing.
> - 2026-12-01 22:30: `home` is a boolean on the Mac; the guest module's option is
>   `hypervisor.home = "<user>"` (was `hypervisor.homes`); the share is named for the guest.
> - 2026-12-01 22:30: ssh is `hypervisor connect <file>` as ProxyCommand; there is no `ssh.sock`.
> - 2026-12-01 22:30: `memory` is the machine's size (lowering is live, raising is at restart);
>   the machine has the Mac's cores less two.
>
> Two things that bite if missed: the guest module and belmont's `nix/nixos/homes.nix` both
> configure `services.samba`, so `homes.nix` must go in the same change that sets
> `hypervisor.home`; and the launchd job must be an agent in `gui/<uid>` running the signed copy
> in `~/Applications`, not the store path.

The handover list: what belmont does per guest once it starts guests with `hypervisor`, and what it
can delete as each checkpoint lands. Paths are in belmont's repository. Nothing here has been
changed in belmont.

## The interface belmont needs

**Flake outputs** (input `hypervisor`, this repository):
- `packages.aarch64-darwin.hypervisor`: the unsigned bundle, `$out/Applications/Hypervisor.app`.
  Never run from the store: macOS grants the virtualization entitlement only to the signed copy.
- `packages.aarch64-darwin.hypervisor-install`: `bin/hypervisor-install`, the one command that
  installs and signs (below).
- `nixosModules.guest`: the guest side, with the option `hypervisor.home`.
- `packages.aarch64-linux.hypervisor-agent`: used by the guest module; nothing to do.

**Once per activation on the Mac, as the owner's user** (not root; idempotent, asks nothing,
no keychain): `hypervisor-install`. It creates the signing identity when missing at
`~/Library/Application Support/hypervisor/identity/` (`key.pem` mode 0600, `cert.pem`; directory
0700; never in the store), and places `~/Applications/Hypervisor.app` signed with it; it does
nothing when that build is already installed. Every build signed with that identity has the
same designated requirement, `identifier "local.hypervisor" and certificate root = H"…"`, so
permissions granted to it survive upgrades. Losing the identity directory loses the grants.
The binary every command below names is
`~/Applications/Hypervisor.app/Contents/MacOS/hypervisor`.

**Per guest on the Mac:**

1. **One file**, `<name>.toml`, written atomically (write beside it, rename). Writing it is the
   whole apply; the running hypervisor picks it up within 2 s. Keys (any other key is an error):

   ```toml
   name = "dev"                                  # the guest's host name; required
   directory = "/var/lib/belmont/guests/dev"     # holds disk.raw; default ~/Library/Application Support/hypervisor/<name>
   disk_size = "200GiB"                          # disk.raw grows to at least this at start
   memory = "12GiB"                              # the machine's memory; default the Mac's less 2 GiB
   home = true                                   # mount the guest's home at ~/<name>; default false
   sound = { output = true, input = true }       # default both false; input asks for the microphone
   nested_virtualization = true                  # /dev/kvm in the guest; default false; no saved state with it
   rosetta = true                                # x86-64 binaries through Rosetta; default false

   [[share]]                                     # one per shared folder; `read_only = true` optional
   path = "/Users/dyl/code"

   [[forward]]                                   # a Mac TCP listener carried to a guest vsock port
   guest = 8080
   listen = "127.0.0.1:8080"

   [[usb]]                                       # a disk image as USB mass storage; `read_only` optional
   image = "/Users/dyl/extra.img"
   ```

   The machine gets the Mac's cores less two, the MAC `02` + sha256(name)[0..5], and one virtiofs
   device per share under the tag sha256(path)[0..36]: belmont's formulas, so the guest's lease
   and its mounts by tag stay as they are. The directory must be the owner's; the hypervisor
   writes `efi-variables`, `machine-identifier`, `machine.vzsave`, `machine.json`, `console.log`
   and `control.sock` there.
2. **One launchd agent** in the owner's login session (`gui/<uid>`, not a daemon):
   `ProgramArguments` = [`~/Applications/Hypervisor.app/Contents/MacOS/hypervisor`, `run`, `<file>`],
   `RunAtLoad`, `KeepAlive.PathState.<directory>/disk.raw`, `ExitTimeOut = 60` (launchd lowers any
   value above 60 to 60, an agent without the key gets 5 s, and a stop ends within 50 s),
   `ProcessType = Interactive` (without it launchd applies light resource limits to the job),
   `StandardErrorPath` `<directory>/hypervisor.log` (all of its logging is standard error).
   - SIGTERM (launchd's stop): the home is unmounted, the machine state is saved, exit 0; the
     next start restores it, so replacing the app and `launchctl kickstart -k` keeps the guest's
     session. If the file's hardware (memory raised, shares, sound, directory) differs from the
     running machine's, SIGTERM shuts the guest down instead (up to 45 s; a guest that cannot
     power off by then is stopped by force and the log says `FORCED STOP` and why) and the next
     start boots.
   - The guest powering itself off ends the process with exit 0; with `KeepAlive` launchd starts
     it again.
   - A saved state is used only if `disk.raw` is untouched since (inode, size, modification time):
     after `belmont build`/`apply` writes the disk the next start is a cold boot.
3. **In the guest's NixOS configuration**: import `hypervisor.nixosModules.guest` and set
   `hypervisor.home = "<user>"` (the user whose home the Mac mounts; unset: no export). The module
   gives the guest sshd on vsock port 22 (the system's sshd configuration and host keys, so the
   guest's users need the Mac's ssh key in `authorizedKeys`), the agent on vsock 1024 and the SMB
   export on vsock 445, as the share named for `networking.hostName`, which must equal `name`.
   The sshd is the unit `hypervisor-ssh@` behind `hypervisor-ssh.socket` (`Accept=yes`, the
   connection on standard input); overriding its `ExecStart` with another `sshd -i` is a supported
   use, and the module can take the command as an option instead if that reads better: ask. A
   switch that changes the unit leaves running sessions alone (`restartIfChanged = false`).
4. **ssh on the Mac**, in place of the relay:

   ```
   Host dev
     ProxyCommand ~/Applications/Hypervisor.app/Contents/MacOS/hypervisor connect <file>
     Ciphers aes128-gcm@openssh.com
     ServerAliveInterval 15
   ```

   `connect <file> [port]` joins its standard streams to that vsock port in the guest (default
   22) and fails with one line on standard error when the guest does not run or does not answer.
   `ServerAliveInterval` ends a session to a guest that panicked or was reset; a vsock connection
   to it does not close by itself. The hypervisor's log has one line per ended connection:
   `a connection to port 22 ended after <s> s: ssh closed it | the guest closed it |
   \`hypervisor connect\` ended without closing it`.
5. **Optional**: `hypervisor plan <candidate file>` prints one line per changed property,
   `<property> <old> -> <new> live|at restart|reduced: …|refused: …` (nothing when nothing changes;
   `<name> starts` when the guest does not run) and exits 1 when something is refused. Any
   `at restart` line is belmont's "restarts guest `<name>`".

belmont hands over: name, directory, disk size, memory, shares, whether the home is mounted. The
hypervisor derives the rest. Without the guest module a guest still boots and is reached through
belmont's daemon over the network; it only lacks ssh over vsock, the home mount and the clock step
after a restore (set `home = false` until the guest has the module).

## Deletable when C8 lands (shares, after the headless set)

- `nix/shares.nix`'s `tag`, the `fileSystems` virtiofs entries and the tmpfiles parents in
  `nix/nixos/configuration.nix`; the guest module mounts shares at their paths.
