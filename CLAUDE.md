# hypervisor

Linux guests on the owner's Mac (M3 Pro, macOS 27) through Virtualization.framework (VZ), in Rust.
One directory, one launchd agent and one process per guest. README.md is the user's view;
behaviour is documented in rustdoc. "Interface" below is the command line anything that runs
guests drives (a shell, nix-darwin, locket), without knowing the hypervisor's files.

## Layout

| Crate | What | Builds on |
|---|---|---|
| `core` | Configuration (`Config`, `Hardware`, the derivations), `plan` (live / at restart / refused), `memory` (the limit among peers), the agent `protocol`, `clipboard`'s connection, `input` mapping, `display` (the guest's mode on a screen, the frame mailbox, frame figures) | Linux and Mac |
| `vz` | Everything that touches macOS: `Machine` over objc2-virtualization, the pasteboard, IOKit power, notifications, display windows and the custom GPU device | Mac |
| `hypervisor` | The binary: `define` (`apply`, `plan`, `delete`, `list`: a definition from the command line), `credential` (a new disk's systemd credentials, on its ESP), `store` (`~/.hypervisor`: the guests' directories), `launchd` (a guest's agent), `run` (one wait for a signal or the machine's stop, beside a 2 s tick on its own thread), `display`, `console`, `connect`; `stop` (a stop's sequence within 50 s), `agent` (the tick's exchange with the guest), `ticker` (the tick's thread), `control` (the socket), `home` (the mount), `forward`, `reconcile`, `session` (the session agent's connection) | Mac (its modules but `run` and `session` test on Linux) |
| `agent` | The guest side: sync, clock, battery, notifications, uinput devices, the session's clipboard and outputs | Linux |
| `gputest` | The GPU path's checks in a test guest on the Mac, run from dev (`cargo run --release -p gputest -- change`), one table; see "GPU tests" | Linux |
| `devices` | The virtio-gpu device's state machine over a `gpu::Renderer`, tested with a recording one; `gpu::Venus` (feature `gpu`) is rutabaga and virglrenderer | Linux and Mac; `Venus` links on the Mac |

`nix/`: `app.nix` (Hypervisor.app, `hypervisor-install`), `darwin.nix` (the Mac's nix-darwin
module, `services.hypervisor`), `guest.nix` (the NixOS guest module), `scratch.nix` (a scratch guest image),
`gputest.nix` (the GPU test guest), `workspace.nix` (crane).

## Invariants

- Unsafe code only in `vz`, each site with `#[expect(unsafe_code, reason = …)]`.
- Decisions are pure functions in `core` (or a module of the binary that compiles on Linux), with
  tests; `run` and `vz` call them.
- An error carries its cause as data (`#[source]`, fields) and its message does not repeat it;
  the binary prints an error with its sources on one line (`chain`). A variant states one
  condition the caller can act on. An error is dropped only where its absence is the meaning,
  with a comment.
- Every build is signed with a self-signed identity the owner holds, without hardened runtime, with
  the one entitlement `com.apple.security.virtualization`, so the designated requirement is
  `identifier "local.hypervisor" and certificate root = H"…"` and permissions survive releases.
  Scratch builds use bundle identifier `local.hypervisor.scratch` and their own identity.
- Derived, never configured: cpus (the Mac's less two), MAC `02` + sha256(name)[0..5], virtiofs
  tags sha256(path)[0..36], memory default (the Mac's less 2 GiB).
- Host↔guest is virtio-vsock only, dialled by the hypervisor: 22 sshd, 1024 agent, 1025 input,
  1026 the session (clipboard, outputs), 445 the home over SMB; `[[forward]]` reaches any other port.
- Stop (SIGTERM) ends within 50 s, because launchd caps `ExitTimeOut` at 60 s (the agent sets 60;
  without the key launchd allows 5 s) and then sends SIGKILL. The thread that waits for SIGTERM
  and for the machine's stop does nothing else. The ticks run on a thread of their own
  (`ticker::Ticker`), and what they act on (the machine, the agent's connection, the forwards,
  the home's mount) is the ticker's state: a tick reaches it one act at a time through the
  ticker's `Handle`. The stop ends the ticker, which takes the state away: no act begins after
  that, the home's command that is running is killed, and the end waits up to 6 s for any other
  act (a connection waits 5 s for the guest, the agent 2 s per answer). A tick kept waiting
  outside an act, by a peer or a file, is not waited for and has nothing left to act on.
  `Running` is locked only for a decision, never across a request, a command or a file. The home
  is unmounted first, within 11 s, then the power button is pressed. A guest that has not powered
  off by 45 s is synced and stopped by force, logged `FORCED STOP` with why (`stop::stop`). No
  guest is saved: Virtualization.framework refuses the save of a machine with the display's
  device ("Invalid virtual machine configuration. Unsupported custom virtio device in
  configuration."), which every guest has, so every start is a boot.
- A guest that restarts itself ends the process too: the framework restarts a guest in place,
  and after a kernel panic's restart vm hung in its firmware for 23 minutes (2026-12-12). The
  sign is the GPU device's reset by a driver that accepted device features, which is the
  guest's kernel handing its devices back (`devices::virtio_gpu::kernel`; the firmware's driver
  accepts none, so its hand-over to the kernel is not one). The home is unmounted, the machine
  stopped at once, and `run` exits 0; launchd starts the guest's agent again, a new machine. Such a reset during
  a stop is the guest powering off: its machine is stopped there.
- Replacing the app (copy to `.new`, `rm -rf`, rename) and `apply` (a definition renamed into
  place) never stop a running guest; hardware changes apply at the next start, live properties
  within 2 s.
- Disk: virtio-blk, caching `cached`, synchronization `full` (a guest flush is an `F_FULLFSYNC`).
  The guest sends no discards: under caching `automatic` the framework handed a running guest
  wrong data after resizes and a 59 GiB fstrim (2026-12-02, dev panicked); not reproduced under
  `cached`, not pinned.
- A guest switch leaves ssh sessions and the home's SMB connection alone: switch-to-configuration
  otherwise stops every changed socket-activated service with its socket, and restarts smbd.
  `hypervisor-ssh@` (a new sshd or configuration changes it) and
  `hypervisor-home` have `restartIfChanged = false`; `samba-smbd` has `reloadIfChanged = true`
  (SIGHUP, connections kept; a new binary runs from the next boot).
- The home's mount is held to be there while the SMB forward carries a connection, which is the
  mount's own. Once it carries none the Mac's listing is asked each tick (`/sbin/mount`): a mount
  it no longer lists is unmounted and mounted again (`home::Mount`). Nothing in the process makes a
  file-system call on the mount point: a point whose server is gone (a mount a killed run left)
  blocks `open` for minutes. The point is listed, created, mounted, unmounted and removed by
  commands that are killed at a limit (`ls`, `mkdir`, `mount_smbfs`, `diskutil`, `rmdir`; 10 s
  for the mount, 5 s for the unmount, 2 s each other).
- Whether the home is mounted is what `/sbin/mount` lists (the kernel's table, no file system
  asked; the point's directory resolved, as the Mac lists it), read after every command and
  never taken from a command's answer. A mount is there when the point is listed after
  `mount_smbfs`, also when that was killed at its limit or by the stop. An unmount is `diskutil
  unmount force <point>`, the one unmount: `/sbin/umount` answers the owner "Operation not
  permitted", with or without `-f`, after waiting on the server (0.1 s served, 11 s for a dead
  mount, minutes unserved), and killed while it waits it holds up every unmount after it. The
  unmount has succeeded when the point is no longer listed; otherwise it fails with what
  `diskutil` said, which the stop logs as `stopping: home not unmounted after <s> s: …`.
- The home is unmounted while the guest answers and its SMB forward is served: the unmount is
  the first step of the stop (`stop::stop`), before the power button is pressed; the forward is held by `run::guest` and closed after
  the stop, whatever becomes of the ticks. It also runs after the ticker's end, so after a
  `mount_smbfs` the end killed has died (waited for 3 s). After the machine stopped by itself
  the same unmount clears a mount without its server (1 s by hand). Before a mount, a file
  system listed at the point is unmounted the same way; a point that cannot be listed with
  nothing mounted there is unmounted by force and listed again. A mount that cannot clear its
  point is tried again after 60 s, then every 5 minutes.
- Memory: the balloon target is the limit; nothing returns a guest's touched memory to the Mac on
  macOS 27.

## Interface

A guest is defined, changed, listed and deleted through the command line; nothing outside the
hypervisor writes its files. A Mac's own guests are declared in its nix-darwin configuration
(`services.hypervisor.guests`), which the module applies with the same command line.

- **Flake outputs.** `packages.aarch64-darwin.hypervisor` is the unsigned bundle,
  `$out/Applications/Hypervisor.app`, never run from the store: macOS grants the virtualization
  entitlement to the signed copy. `packages.aarch64-darwin.hypervisor-install` installs and
  signs it. `darwinModules.default` is `services.hypervisor` (below). `nixosModules.guest` is the
  guest's side, with its options `hypervisor.home`, `hypervisor.ssh.enable` and
  `hypervisor.sound.enable`; `packages.aarch64-linux.hypervisor-agent` is what it runs.
- **Storage.** `~/.hypervisor` (`HYPERVISOR_HOME` instead, for tests and scratch guests) holds a
  directory per guest, `<name>/`: `config.toml` (the definition), `disk.raw`, `efi-variables`,
  `machine-identifier`, `console.log`, `control.sock` and `hypervisor.log` (its agent's log). It
  also holds the signing identity, `identity.pem`: a guest's name is lowercase letters, digits and
  `-`, so no entry of the hypervisor's is a guest's. The directories are the hypervisor's own;
  their layout is not an interface.
- **`hypervisor apply <name> [--memory SIZE] [--disk SIZE] [--no-home] [--no-sound | --sound output|input…]
  [--nested-virtualization] [--rosetta] [--share PATH[:ro]]… [--forward ADDR:PORT=vsock:PORT]…
  [--usb IMAGE[:ro]]… [--label KEY=VALUE]… [--image FILE|-] [--credential NAME=FILE]… [--json]`**
  defines the guest or replaces its definition. The arguments are the whole definition: an
  option left out is its default (memory: the Mac's less 2 GiB; the home and both sound streams
  on, as the display is: the Mac offers them and the guest's module decides whether it uses
  them; everything else off or empty), so applying the same arguments again changes nothing. A
  guest without a disk needs `--image`: a raw disk image, or one compressed with zstd (it begins
  with the frame magic `28 B5 2F FD`; its frames are decompressed one after another, each
  checksum checked, as `zstd -d` does), `-` for standard input, written sparse (zero blocks
  skipped) to `disk.raw`; the image is not read when the disk exists. Each `--credential NAME=FILE` is a systemd credential of that new disk: FILE's bytes are
  written to `/loader/credentials/<NAME>.cred` on its ESP (the GPT's first partition of type EFI
  System, read with 512-byte blocks; a FAT volume), where systemd keeps credentials on the ESP,
  making `loader/` and `credentials/` where absent and replacing the file. NAME is letters,
  digits, `.`, `_`, `-` and `@`, not `.` or `..`; FILE is not `-` (standard input is the
  image's). FILE is read only when the disk is made, as the image is, so an absent FILE is no
  error for a guest that has its disk. The disk is made as `disk.part`, its credentials written,
  and renamed to `disk.raw`: a disk never exists without them, and a failure (no GPT, no ESP, an
  ESP that is not FAT, a FILE that does not read) leaves no disk and says why. Credentials are not
  part of the definition: `config.toml` does not hold them, and `plan` neither takes nor shows
  them. Then the guest's launchd agent is written and, unless it is loaded,
  loaded, which starts the guest; a running guest applies the new definition within 2 s. It
  prints the plan (below) and exits 0; a refused change prints the plan, writes nothing and
  exits 1. `--json` prints the changes as one array of `{property, old, new, effect, reason?}`,
  `effect` one of `starts`, `live`, `at restart`, `reduced`, `refused`.
- **`hypervisor plan <name> [same options]`** prints what `apply` would: a line per changed
  property, `<property> <old> -> <new>` then `live`, `at restart`, `reduced: <why>` or
  `refused: <why>`; `<name> starts` when the guest does not run; nothing when nothing changes. It
  exits 1 when a line is refused. A line `at restart` is a change that needs the guest restarted.
  Memory below the machine's size is `live` (the balloon), above it `at restart`;
  `memory 8GiB -> 1GiB refused: below the minimum 2GiB` is a definition that asks for less than a
  guest runs with: a running guest keeps the memory it has, and none starts. Labels, the home,
  forwards and USB disks are live; sound, shares, the disk's size, nested virtualization and
  Rosetta are at restart.
- **`hypervisor delete <name>`** unloads the guest's agent (launchd sends SIGTERM: the guest
  powers off within 50 s), removes the agent's file, waits up to 60 s for the guest to stop, and
  removes its directory, disk included. A guest that is not there is an error.
- **`hypervisor list [--json]`** prints every defined guest: `NAME STATE MEMORY DISK DISPLAYS
  LABELS` with a header, `running` or `stopped`, `-` for none. `--json` is one array of
  `{name, running, memory, disk, labels, displays}`: `memory` and `disk` as the definition states
  them (`"12GiB"`, or `null` for the default), `labels` an object, `displays` the open
  displays' numbers.
- **Labels** are the owner's notes on a guest (`--label owner=locket`): stored in the definition,
  listed, never acted on. A key is letters, digits and `.`, `_`, `/`, `-`.
- **Supervision.** Each guest is one launchd agent of the user, `local.hypervisor.guest.<name>`
  in the login session (`gui/<uid>`, where windows, sound and permission prompts live), its file
  in `~/Library/LaunchAgents`, so launchd loads it at each login: `ProgramArguments` the program
  that applied it (the installed app's) `run <name>`, `RunAtLoad`, `KeepAlive` (run again
  whenever it ends: powered off, restarted itself, failed, at most once each 10 s),
  `ExitTimeOut = 60`, `ProcessType = Interactive` (without it launchd throttles the guest), its
  output in `<name>/hypervisor.log`, and `HYPERVISOR_HOME` when it was set. An agent already
  loaded is not reloaded: a changed file (another program) is loaded at the next login, and
  `apply` says so. Loading needs the user's login session; without one `apply` fails after
  writing the definition and the agent, which launchd loads at login.
- **`hypervisor run <name>`** runs one guest in the process until it powers off, restarts itself
  or is sent SIGTERM; the agent's command. It refuses a guest that already runs.
- **`hypervisor display <guest> [open | close <n>]`**, `open` by default: `open` opens the
  lowest display that is off in a new window and prints its number; `close <n>` closes one. A
  request the guest cannot meet (`every display is open`, `display <n> is not open`) fails with
  one line. `display`, `console` and `connect` fail with ``guest `<name>` does not run`` when it
  does not. Each command is one request on the guest's control socket, so anything else on the
  Mac (a shell alias, a launcher, a key binding) is a caller of the same.
- **The Mac's module.** `darwinModules.default`, `services.hypervisor`:
  - `enable`; `user` (default `system.primaryUser`), whose guests these are;
  - `package` (default this flake's `hypervisor`), installed in the user's `~/Applications` and
    signed at each activation by `hypervisor-install`, as the user;
  - `identity` (default `null`: `~/.hypervisor/identity.pem`, created when missing): a file with
    the signing key and certificate in PEM, readable by the user (a secret's path);
  - `guests.<name>`: `memory`, `disk` (sizes, or `null`), `image` (a disk image, raw or
    compressed with zstd, read when the guest has no disk), `credentials` (`attrsOf str`, a
    credential's name to a file: the systemd credentials of a disk made from `image`), `home`,
    `sound.output`, `sound.input` (each default true), `nestedVirtualization`, `rosetta`,
    `shares` (`{ path; readOnly; }`), `forwards` (`{ listen; guest; }`), `usb`
    (`{ image; readOnly; }`), `labels` (`attrsOf str`); each applied at activation with
    `hypervisor apply`, a failure said and not fatal. A declaration removed leaves its guest.
    The activation runs as root and the CLI as `user`, so credentials are handed over as
    systemd's `LoadCredential=` does: root copies each file that exists into a fresh directory
    of `user`'s (`mktemp -d` in `/tmp`, mode 0700, each copy 0400), passes `--credential
    <name>=<dir>/<name>` for every declared credential (an absent file fails the apply only when
    it makes the disk) and removes the directory after the apply, whatever its outcome. Guest
    and credential names are checked by assertions;
  - `command` (read-only): the `hypervisor` wrapper, also on the PATH, which run by root runs
    the CLI as `user` (`sudo --user --set-home`), so a root daemon drives the user's guests
    through it.
  It touches no guest it does not declare.
- **Install.** `hypervisor-install [--app <bundle>] [--identity <file>] [--destination <dir>]
  [--identifier <id>]`, as the owner's user: it asks nothing and uses no keychain. It creates the
  identity when missing (`~/.hypervisor/identity.pem`, mode 0600: the key and its self-signed
  certificate) and places `~/Applications/Hypervisor.app` signed with it; it does nothing when
  that build is installed. Losing the identity loses the permissions granted to it.
- **The definition** is `config.toml`, the hypervisor's own, which `apply` writes; its keys are
  `Config`'s rustdoc (`memory`, `disk_size`, `home`, `sound`, `nested_virtualization`, `rosetta`,
  `[[share]]`, `[[forward]]`, `[[usb]]`, `[labels]`), and the guest's name is its directory's.
  The hypervisor writes `efi-variables`, `machine-identifier`, `console.log` and `control.sock`
  beside it and expects `disk.raw`: it installs no system. The definition says nothing of
  displays: every guest has the display device, and a start opens no window ("Display").
- **A stop and the next start** are the "Stop" invariant above: a stop powers the guest off and
  a start boots it.
- **The guest** imports `nixosModules.guest`; its options have defaults that serve:
  `hypervisor.home` is the first user with `isNormalUser` by name (`null`, no export, when there
  is none), `hypervisor.ssh.enable` (true) is sshd on vsock port 22 with the system's sshd
  configuration and host keys, its TCP port closed (`services.openssh.openFirewall` defaults to
  false), and `hypervisor.sound.enable` (true) is virtio-snd's settings for the Mac's devices.
  Nothing outside the module sets its units. `networking.hostName` equals the guest's name: the
  SMB share is named for it. The module configures `services.samba` itself. Its sshd is the unit
  `hypervisor-ssh@` behind `hypervisor-ssh.socket` (`Accept`, the connection on standard
  input). Its notification server owns `org.freedesktop.Notifications` on each session bus, so a
  guest runs no other. Without the module a guest boots and lacks ssh over vsock, the home, the
  clock step after the Mac sleeps, and the rest of "Invariants" that names a guest unit.
- **ssh on the Mac.** `hypervisor connect <guest> [port]` joins its standard streams to that
  vsock port (default 22), and fails with one line when the guest does not run or does not
  answer:

  ```
  Host dev
    ProxyCommand ~/Applications/Hypervisor.app/Contents/MacOS/hypervisor connect dev
    Ciphers aes128-gcm@openssh.com
    ServerAliveInterval 15
  ```

  `ServerAliveInterval` ends a session to a guest that panicked or was reset: a vsock
  connection to it does not close by itself. The log has a line for each connection that ends:
  `a connection to port 22 ended after <s> s: ssh closed it`, `the guest closed it`, or
  `` `hypervisor connect` ended without closing it``.
- **Permissions**, each given once per signing identity by the owner: the microphone at the
  start of a guest with `sound.input`, notifications at a guest's first, and files on network
  volumes for the home.
- **The home needs the app's identity allowed access to files on network volumes** (TCC's
  `SystemPolicyNetworkVolumes`, "Network volumes: allows specified apps access to files on
  network volumes" in Apple's Privacy Preferences Policy Control reference; the owner's switch
  is under System Settings > Privacy & Security > Files & Folders, and Full Disk Access,
  `SystemPolicyAllFiles`, which tccd asks first, grants it too). macOS counts a command the app
  runs as the app (its responsible process), so without the consent every `open` of the mount
  point by `ls`, `mount_smbfs` or `diskutil` waits on tccd past its limit: such an identity can
  neither list the point, mount over it nor unmount it, and a stop leaves the mount behind. The
  consent cannot be read: there is no documented API for these services, and the probe is the
  `open` that waits. So nothing is checked at start; each command killed at its limit says in
  its error that this consent is the likely cause and where it is given, logged once, and the
  mount is tried again after 60 s and then every 5 minutes. A scratch identity
  (`local.hypervisor.scratch`) needs its own consent. The commands are run as the app's, never
  with responsibility disclaimed: that would pass by the owner's consent.

## Display

- Every guest has the GPU device (`devices::gpu` over rutabaga and virglrenderer), with the
  sixteen scanouts virtio-gpu allows (`VIRTIO_GPU_MAX_SCANOUTS`); the file has no key for it. A
  **display** is one scanout. It is either off, which the guest sees as a connector with nothing
  plugged in, or open, shown in exactly one Mac window: opening a window plugs the display in,
  closing it unplugs it. A start opens no window, and the guest runs on with every display off.
- The guest learns a change as virtio-gpu defines: the device raises `VIRTIO_GPU_EVENT_DISPLAY`,
  and the guest reads the display's enabled flag and its EDID. The EDID carries one mode, the
  window's content size in pixels at the refresh rate of the screen the window is on, the
  physical size that mode covers on that screen (so the guest's compositor derives its scale),
  and an identity per display: the maker `HVZ` (a PNP ID neither the registry nor the hwdb's
  list of it assigns, so a compositor shows no company's name), the name `<guest> <n>`, which is
  the window's title, and the serial number `<n>`, the scanout's index. The identity is how a
  compositor tells two displays of one guest apart and keeps its settings for each.
- The window is an ordinary one: titled, resizable, movable, miniaturizable, with macOS's own full
  screen and no tabs. It opens as macOS places a document window: its content two thirds of the
  visible frame of the screen with the key window, centred, cascaded from the last one. The mode
  changes when a resize ends (`windowDidEndLiveResize`, or a resize without a live one: a zoom
  or a tile), when the window enters or leaves full screen, and when it moves to another screen
  or its screen's scale or refresh rate changes. During a drag the layer scales the last frame.
- In the guest, niri is one compositor with one output per open display (measured with gputest's
  `displays` rows: it starts with every display off, takes a display as an output when it opens,
  and moves a closed output's windows to another). Its own bindings move focus, windows and
  workspaces between outputs.
- The control socket's `Display(Open | Close { display } | List)` is what `hypervisor display`
  and `hypervisor list` send: `Open` plugs in the lowest display that is off and answers its
  index, `Close` unplugs one, `List` answers each open display's index, mode, refresh rate and
  screen; a request the
  guest cannot meet answers why. A window's close button is `Close` for its display. AppKit's
  part of a request runs on the main thread, which the control thread waits for.
- A presenter per open display is made with its window and ended with it. Flushes are numbered
  per display, not per presenter: closing answers every flush staged for the display, and the
  next presenter of it numbers on from there (`core::display::Mailbox`), so no flush waits on a
  window that is gone.
- The app is an accessory, without a Dock icon, while no display is open, and regular while one
  is. `Open` activates the app and makes the new window key: the user asked for it at that moment.
  Nothing else takes focus.
- A scratch app (`vz::scratch`: the bundle identifier `local.hypervisor.scratch`) takes nothing of
  the owner's session: its windows open where macOS places them, ordered front without
  activating the app or becoming key, it never taps the keys, it has no clipboard, and its
  notifications are logged, not shown.
- The device runs on one renderer thread; a presenter thread per display waits for a flushed
  frame, then for the `CAMetalLayer`'s next drawable, copies the newest frame staged by then (a
  blob's host memory, or a 2D resource's pixels) into it and presents it at once. A flush is
  answered once the GPU has copied its frame, or, paced, at the display's refresh after.
- The guest's frame clock is the Mac screen's. The device offers `F_FLUSH_REFRESH` (feature bit
  23, this device's own, the last device-specific bit below the transport's). The guest module
  carries a patch to Linux's virtio-gpu in `boot.kernelPatches`
  (`nix/virtio-gpu-flush-refresh.patch`, applied to a kernel of 7.3 or later) that accepts it:
  every flush of a primary plane is fenced, on a fence context of its output's own (a fence
  signals the earlier ones of its context, so no other display's or command's answer signals
  it), the commit does not wait for it, and the commit's flip event is sent from the fence's
  callback when the device answers, stamped with the time of the answer: niri holds back an
  event stamped less than half a refresh after the last one (`VBlankThrottle`) for the rest of
  the refresh, and the vblank timer's last vblank, which `drm_crtc_send_vblank_event` stamps, is
  up to a refresh old. A commit that sends no flush keeps the timer's event, and the timer stays
  for clients that wait on vblanks. It is the shape of "drm/virtgpu: Make vblank event
  dependent on the external sync" (dri-devel, v4, 2025, not merged), with the event on the
  answer; QEMU answers a GL scanout's flush when its UI has shown it
  (`virtio_gpu_handle_gl_flushed`).
- A paced flush (fenced, from a driver that accepted the bit) is answered at the display's first
  refresh after its frame is copied, one period of its mode after the copy at most, so an
  occluded or miniaturized window holds nothing longer (`core::display::Mailbox` over a
  `Clock`). The clock's refreshes are the mode's period apart in the phase of the last tick of
  the view's display link (`CADisplayLink.timestamp`), which runs at the screen's rate while the
  guest is active (`Refresh`); an offscreen display's are its own from 0. A time-constraint
  thread per display gives the answers on the clock: macOS wakes it within 0.1 ms, where an
  8 ms wait at user-interactive wakes 2 ms late (M3 Pro, 2026-12-04); answered from the
  link's callbacks on the main thread instead, the webgl page flushed 6 to 10 ms apart at
  120 Hz, 103 times a second. Presentation stays on arrival. Each display follows its own
  window's screen: its clock and its link's rate change with the screen.
- Measured with a patched guest (gputest image, Linux 7.3.1, M3 Pro, 2026-12-04), a minute
  each: offscreen at 60 Hz the webgl page flushes 59.82 times a second, 3578 of 3588 intervals
  one refresh (58.75 unpatched); at 120 Hz the text page 119.3 (115.5 unpatched), 3561 of 3578
  one refresh, and the webgl page 115.3, a frame that takes longer than a refresh taking two.
  In a window on the built-in panel at 120 Hz the webgl page flushes 116.7 times a second,
  6941 of 7003 intervals one refresh (unpatched 118.1, 7012 of 7084), flush to screen 17 to
  21 ms (unpatched 18 to 20); on the Dell at 60 Hz the terminal flushes 59.73, 3555 of 3583
  one refresh, flush to screen 30 ms. On the built-in panel the terminal, bound by the guest's
  CPUs, flushes 90.3 times a second, flush to screen 8.8 ms (unpatched 85.8 to 100.8 in three
  runs): a frame later than a refresh is flushed when it is drawn, as the
  previous flip is answered by then.
- A kernel without the patch does not accept the bit, and its flushes are answered at the copy:
  its frame clock is the kernel's own vblank timer at the mode's refresh rate (Linux 6.19 on),
  which no answer moves. The timer sends the flip event and the compositor commits its next
  frame once it has both that event and a new picture, so a flush follows the later of the two:
  120.0 flushes a second while pictures come early, the client's own period when they come late
  (measured, Linux 7.3 under niri).
- niri scans a full-screen client's buffer out directly and applies a commit only when its
  buffer's fence has signalled (Smithay's dmabuf blocker), so a client's frame is serial: the
  flush and its frame callback, the client's CPU work, its GPU work, the fence, the next flush.
  Measured on gputest's webgl page (M3 Pro, the Mac otherwise idle, 2026-12-04): 1.8 ms from a
  flush to Firefox's first commit, 4.1 ms from there to the end of its GPU work (6.6 ms at the
  90th percentile), and 0.4 to 1.1 ms from that end to the flush when the frame is late; the
  frame takes a second refresh when the sum passes 8.3 ms. The same path from niri's own fence
  to its flush, on the terminal page, is 0.2 ms.
- A timer wakes an idle guest CPU late: a guest thread that sleeps for a time t wakes up to t/2
  late, 10 ms at most, when its CPU was idle, and 0.06 ms late when its CPU was busy (measured
  with Python's `time.sleep` in a test guest and in `dev`, 2026-12-04: an 8 ms sleep wakes 1 to
  4 ms late). That is the lateness macOS gives a Mac thread's own sleep (`nanosleep` in a
  launchd job of type `Interactive`: t/2, 10 ms at most, at every quality-of-service class and
  at latency tier 0; a job of type `Standard` wakes 8t late, 150 ms at most), so it is the wait
  Virtualization.framework makes for an idle CPU's timer; the app's activity options and the
  class of the machine's queue do not change it. The kernel's vblank timer is such a timer: on
  an idle CPU the flip event comes up to 4 ms late, and a page whose pictures come early
  flushes 6.8 to 9.7 ms apart (10th to 90th percentile). The presenter's one waiting frame
  takes that up, 1018 of 1023 frames shown a refresh apart, at the cost of that frame's wait.
- A request with `FLAG_FENCE` on a ring of its context is answered when the renderer signals
  that fence, so a guest's swap throttle follows the GPU. A fenced request that names no ring is
  the device's own 2D work, done when it is answered.
- The driver resets the device when the guest's firmware hands it to the kernel and when the
  guest restarts (`customVirtioDeviceWillReset:`). After a reset the device holds nothing of the
  last driver: the requests not yet answered are dropped with their elements, the blobs are
  unmapped from the host-visible region, then the renderer's contexts and resources are
  destroyed, all before the next driver's first request, and fences are counted anew. The
  display keeps its picture until the next flush.
- Presenting on arrival into a drawable is measured (2026-12-02, built-in panel, 3600x2338,
  full-screen terminal scrolling, Mac load 3 to 5): a frame is on the screen 9.5 ms after its
  flush, of which 0.5 ms waiting for the GPU, 0.7 ms copying, and one 120 Hz refresh. A
  presenter driven by `CAMetalDisplayLink` shows the same frames after 29 ms. The renderer's
  textures have no IOSurface a layer could show, and the copy is what orders a frame after the
  renderer's own GPU work on it.
- A burst after stillness (a window's open or close animation, 150 ms) is what an adaptive
  panel loses: under a still picture the built-in panel refreshes every 41.7 ms, and the first
  frames wait for that refresh (measured: first frame on the screen 36 to 77 ms after its
  flush, 5 to 14 of a burst's 19 frames shown). So each view holds a `CADisplayLink` at the
  display's full rate from the guest's input or flush until a quiet second (`Refresh`): a burst
  inside it shows 19 of 19 frames, the first after 7 to 9 ms. The layer has three drawables,
  as macOS returns the one last shown only at the next refresh. A panel of a fixed rate has no
  slow refresh to wait for.
- `HYPERVISOR_OVERLAY=1` shows each second's frames over the picture's bottom left corner
  (frames/s, frame time, flush to screen, GPU queue, key to flush) and logs every second, for
  looking at a scratch guest.
- `HYPERVISOR_RECORD=<file>` records what the presenters see (input, flushes, waits for a
  drawable, frames on the screen) a line an event; `core::display::replay` replays a recording
  against a model of the display in tests, on Linux.
- `HYPERVISOR_SNAPSHOT=<file>` writes the frame a presenter is about to show to that file as a
  PNG whenever the file is not there (`core::display::snapshot`): removing the file asks for the
  next frame. It is the guest's picture as the device handed it over, before the layer scales it.
- `HYPERVISOR_TEST_SCREEN=offscreen[:<width>x<height>@<hz>]` (default 3600x2338@120, the built-in
  panel's scaled mode) opens each display in that mode and without a window: no screen, focus or
  pointer is touched, and runs go on with the Mac's screen locked. The presenter copies frames
  into textures as into a layer's drawables, one frame a refresh of its own clock
  (`core::display::offscreen`), records them, answers flushes and offers snapshots the same way.
  Input reaches such a guest through `hypervisor connect <guest> 1025`.
- A guest client that renders without waiting for the compositor (glmark2, 1,700 frames/s) fills
  the GPU's queue: the copy waits 27 to 35 ms for the GPU behind the client's frames, as the
  guest compositor's pass does before it, and the layer's drawables at that latency bound the rate.
- `vz::display` is `window` (the window and the guest's display as it shows it), `presenter`
  (the layer, the frames' mailbox and the thread) and `input` (the view, the key tap, the
  cursor); what they decide without macOS is `core::display`, tested on Linux. Every 5 s of
  frames a presenter logs their rate and, as mean/max, flush to drawable, the copy's wait for
  the GPU, the copy, and flush to screen. The threads between a key and its frame are spawned
  by `qos::interactive`.
- The guest's mode is the pixel grid that reaches the panel resampled at most once: the panel's
  native mode where the screen's backing store is a whole multiple of it (the layer draws each
  guest pixel as a block, which macOS scales back exactly), else the backing store's size, drawn
  1:1 (a scaled mode, which macOS resamples once for every app). The layer is tagged sRGB. The
  guest's compositor picks its scale from the panel's size in the EDID.
- The pointer is the Mac's cursor. Its position over a view goes to the guest as one absolute
  pointer (`hypervisor pointer`, uinput) with buttons and high-resolution wheels; macOS's
  scrolling, momentum included, is the wheel. A compositor maps the pointer's axes over its
  layout's bounding box, so the view gives its point as a share of that box by its display's
  output in the layout: `hypervisor-agent session` reports each output's place in logical pixels
  (`wl_output` and `xdg-output`, the output matched to its display by the model, the EDID's name,
  as Wayland carries no serial) whenever the layout changes, and the hypervisor logs it
  (`layout: display 0 at 0,0 1512x982, …`). So the pointer lands where the cursor is wherever
  the compositor puts an output and at any scale; a display not yet reported spans the axes,
  which is right while it is the only one. A view tracks the pointer whenever the cursor is over
  it, its window key or not (`NSTrackingArea`, active always).
- Keys go to the guest while one of its windows is key, and a window that stops being key or closes
  releases the keys it holds (`core::input::Keyboard`). Every key up comes from one local event
  monitor (`NSEvent addLocalMonitorForEventsMatchingMask:`, as GLFW's): `NSApplication` sends a
  window none for a key released while Command is held. The keys macOS keeps for itself (Command-Tab,
  Mission Control) go to it through an event tap from an `Open` or a click in one of its windows
  until Control-Option-Command-Escape: one state per guest, not per window. Its image over
  the view is the guest's cursor plane image and hot spot (`UPDATE_CURSOR`); `MOVE_CURSOR` is
  answered on the device's queue and dropped. So the pointer never waits for a guest frame, and
  pointer motion costs the renderer nothing.
- Linux shows virtio-gpu's cursor plane only to atomic clients that set
  `DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT` and the plane's hot spot. `nix/niri.nix` is niri with
  Smithay patched to do so, and the guest module's default `programs.niri.package`; a compositor
  without it draws its pointer into the frame, under the Mac's arrow.
- The device offers the guest Vulkan through Venus, and nothing else: the Venus capset alone.
  The guest's OpenGL is zink on it. The guest module's Mesa (`nix/mesa.nix`) names zink for such
  a device and turns off zink's host image copies there:
  under Venus they are a CPU copy on the worker's ring thread, and a staging buffer is memory the
  Mac's GPU copies from. It is Mesa 26.3 with a patch to its Wayland WSI
  (`nix/mesa-wsi-wayland-explicit-modifiers.patch`): niri offers a fullscreen surface
  its scanout formats first, which on virtio-gpu carry no modifier, and without the patch Mesa's
  WSI then presents a copy of each image in a buffer whose row pitch (the width rounded up to
  256 bytes) is not the one niri's zink imports it with (16 on Metal), so each row is drawn
  further along than the last. With it a driver that presents such images by a copy takes the
  first tranche with explicit modifiers, linear, and presents its images themselves. The Mac's
  render server runs a worker process per context on KosmicKrisp (`nix/kosmickrisp.nix`: Mesa
  main and `nix/kosmickrisp/`), so a driver fault ends one context.

## GPU tests

- `gputest change` is gate 1, for any change to the driver stack, the device or the presenter. Its
  checks, each a row of one table with its verdict and seconds:
  - `gpu-check` and `replay`, on the Mac with no guest and before it starts (the guest holds the
    Mac's lock): `nix run .#gpu-check` and `.#gpu-replay` (see "Build and test") of the commit
    `--rev` (default this tree's HEAD, a commit on a branch of dev's repository), built on the Mac
    at background priority. `gpu-check` passes when it exits 0; `replay` when it replays frames
    with their passes timed, and its speed is its line: passes, GPU ms and wall ms a frame;
  - `upload`: `guest/upload.c`, 900 GL texture uploads (row length, skipped pixels and rows,
    alignment, from memory and a pixel buffer, whole and sub-rectangles; widths 61 and 3600, whose
    rows are not a multiple of 16 and of 256 bytes), read back and compared, on zink and Venus,
    whose versions must be OpenGL ES 3.2 and, in the core profile, OpenGL 4.6; a failure is run
    again on llvmpipe, whose result the row adds;
  - `scene-<name>`: `guest/scenes.c`, still scenes rendered offscreen and read back (glyphs
    uploaded into an atlas and drawn as text, blending, scissors and viewports, sRGB, a 4x
    resolve, a readback into a pixel buffer with a row length, mipmaps, a blur at 2/3 scale,
    blits, a 3600x2338 upload with a row length), on zink and Venus and on llvmpipe in the same
    guest, the two compared under the scene's bound in `guest/scenes.list` (WebRender's reftest
    `fuzzy(<channel>,<pixels>)`; exact where every pixel is a copied texel or an uninterpolated
    colour). A scene beyond its bound keeps both renderings and their difference as PNGs;
  - `vk-copy`: dEQP-VK's copies between buffers and images under deqp-runner, against
    `guest/venus-kk-fails.txt` (Mesa CI's baseline form; an improvement is a line to remove);
  - `firefox-windowed-<width>`, `firefox-fullscreen`: Firefox draws `guest/pattern.html`, a
    pattern whose every pixel names its own place, and the display's snapshot must hold it
    exactly (`pattern::find`). niri offers a full-screen window its scanout tranche first, whose
    formats carry no modifier: without the WSI patch its swapchain takes Venus's prime blit,
    whose row pitch is not the one niri imports (see "Display"); a windowed one has modifier 0
    and the linear path. Full screen at 3600 pixels is the case the prime blit broke;
  - `rate-<work>`: a workload full screen, Firefox in kiosk mode on a page of `guest/pages/`
    (`text-script`, a long article that its own script scrolls with `scrollTo` each frame, on
    Firefox's main thread; `text-wheel`, the same article scrolled by the wheel, a quarter of a
    detent each 120 Hz refresh written by the Mac to the guest's input port as the window's view
    writes a trackpad's scrolling, which Firefox scrolls on its compositor's thread (APZ): a
    user's scrolling; `webgl`, 20,000 instanced triangles; `heavy`, cards of backdrop filters,
    shadows, gradients and canvases under a blurred header, scrolled by its script) or foot
    printing numbers (`terminal`). Its speed is the frames the presenter showed (`shown` events
    of `HYPERVISOR_RECORD`) in 5 s of the Mac's clock, begun 2 s after the page's title says it
    has drawn 60 frames (2 s after the terminal's window opens), with the frames the guest
    flushed, the refreshes that presented no frame (a 25 ms interval misses two), and the 99th
    percentile of the intervals between frames shown (the longest is printed beside it: one
    late frame sets it, to a whole number of refreshes). With it are the Mac's one-minute load
    average and the CPUs busy over the window (two listings of `ps`): the test guest's (its
    hypervisor, render server and workers, and its virtual machine's process) and the rest of
    the Mac's. A rate measured while the rest kept more than 2 CPUs busy (`rate::LOADED`) says
    `measured under load`: another guest's build takes the CPUs and the GPU's clock the rate
    depends on, and the row's verdict does not change. Its verdict is its still picture
    (`#still`, the same page held at one frame) on zink and Venus against the same picture drawn on the CPU, taken
    first (WebRender's software renderer presenting shared memory, WebGL on llvmpipe; foot draws
    on the CPU either way), under its bound in `guest/rates.list`: glyph edges for the text rows, edge
    pixels for `webgl`, and for `heavy` a coarse bound, as the two blend its gradients and
    translucent layers a step or two apart across most of the page. llvmpipe's own buffers are
    dma-bufs niri scans out full screen and the device cannot show.
  - `displays-<row>`, last, as each starts from the state the one before leaves (`displays.rs`):
    niri restarted with every display closed stays up with no output (`start-off`); the display
    `Open` opens is display 0, an output with its EDID's identity and the offscreen mode
    (`open`); a second is display 1, a second output (`second`); with display 1's output put
    left of display 0's in niri, against their order, the hypervisor logs that layout from the
    guest's session and a click at the middle of each display, placed by it, focuses the
    maximized window on that display's output (`pointer`); display 1 closed, its window moves to
    display 0's output (`closed`). Then display 0 alone, at niri's own place, without windows.
  A row's speed is printed only when every check of the gate ran in the run and passed:
  otherwise it says `speed withheld`.
- The rates are of the offscreen display, which shows at most one frame each refresh of a fixed
  120 Hz clock of its own (`core::display::offscreen`): a frame copied by a time takes the first
  refresh after it that no frame took. On a screen the presenter waits for a `CAMetalLayer`'s
  drawable instead, the built-in panel is adaptive (a burst after stillness waits for its slow
  refresh unless the `CADisplayLink` hold runs) and WindowServer composites the window. So
  offscreen counts what the guest and the GPU path deliver at 120 Hz without the window server's
  pacing: for a steady animation it is what the panel shows; a burst after stillness and the
  wait for a drawable are not in it.
- `--env VAR=value` runs the guest's programs with a driver variant; `--host-env VAR=value` runs
  the hypervisor, and so the render server and its workers, with a variant of the Mac's driver
  (`VK_DRIVER_FILES=<a KosmicKrisp build's ICD file>`), so a driver change is judged without a
  new app. `--only <prefix>` runs some checks; `--keep` leaves the guest up for the next run.
- `gputest accept` is the gate's own acceptance, in one boot: the Firefox checks with nixpkgs'
  stock Venus driver, without the WSI patch
  (`VK_DRIVER_FILES=/etc/mesa-stock/share/vulkan/icd.d/virtio_icd.aarch64.json`), where
  `firefox-fullscreen` must fail, then with the image's, where all must pass.
- What runs the checks is a guest image and a scratch app. `--image` is a flake output (default
  this tree's `#gputest-image`) or an image's store path on `build`: it is built there with a root
  in `build:~/gputest-images` (the newest four kept) and copied once per store path to the Mac's
  `/tmp/gt/image/<hash>.raw` at background priority (the two used last kept). `--app` is a
  Hypervisor.app on the Mac (default `/tmp/gt/Hypervisor.app`, the scratch app built from this
  branch). A branch is judged by its own tree's image and app: the image follows the guest's code
  alone, as the agent builds from `agent` and `core` over crane's dummy workspace.
- Each run starts the guest from a clone of the image, offscreen (`HYPERVISOR_TEST_SCREEN`; another
  mode with `--host-env HYPERVISOR_TEST_SCREEN=offscreen:<width>x<height>@<hz>`, or a window of
  the scratch app with `--window`), under the Mac's lock, opens display 0 through the control
  socket, and stops the guest by its own pid; the Mac stops a guest 300 s after its start
  whatever became of the run (`session::LIMIT`). Frames and scenes are kept on dev in
  `$TMPDIR/gputest-frames/`.
- The hypervisor and the native rows' programs run as launchd jobs of the owner's login session
  (`session::job`: `launchctl bootstrap gui/<uid>` of a file in `/tmp/gt`, `ProcessType =
  Interactive` as the installed agent has, removed with `launchctl bootout` when the guest stops
  or the program exits), so their threads are scheduled as the installed hypervisor's: 31 to 46.
  What `locket ssh laptop` starts inherits its daemon's priority, 20 on every thread, below the
  guest's own vCPUs at 31, and `taskpolicy` and `nice` cannot raise it; a rate measured that way
  is not the product's.
- A run's scripts on the Mac go over one `locket ssh` connection (`session::Shell`), as a
  connection takes 1.7 s to open. The native row's `devices` tests build from that crate's
  source over crane's dummy workspace, so a commit that leaves `crates/devices` alone finds
  them built.
- The Mac's GPU also draws the owner's screens: the pattern page draws for 5 s after each layout
  and then rests, deqp-runner runs two tests at a time, and runs on the Mac go through the
  coordinator, each under 30 s with two minutes between; long suites only while the owner is away.
  The rate pages draw only while their rate is measured: a still picture repaints one pixel a
  channel apart for 5 s, so the display has frames to snapshot, then rests.

## Build and test

- Build on dev (aarch64-linux) in the flake's shell (direnv, or `nix develop -c`), under `nice`,
  one worktree per branch (each has its own cargo build directory) and at most two builds at once.
- A branch's gate: `cargo fmt --check`, `cargo clippy --workspace --all-targets`,
  `cargo clippy -p vz -p hypervisor --target aarch64-apple-darwin` (the Mac
  code, type-checked on dev: rutabaga's build script asks pkg-config for virglrenderer, which the
  shell answers for that target with the version alone) and `cargo test --workspace`.
- Tests are in-process Rust tests of logic, with property tests (proptest) where a law holds:
  configuration and its errors, plans, the memory limit, a stop's sequence and budget, the
  agent's exchange and wire, reconcile, the definitions' directory, a new disk (a zstd image,
  credentials on its ESP, in a GPT disk the test makes), the command line, a guest's agent, the
  control socket, forwards, the console, the clipboard's connection, input mapping, the
  display's model. The suite runs in under a second. What
  touches Virtualization.framework, AppKit or IOKit (`vz`, and `run` and `session` of the
  binary) has no tests: what it decides is a function of `core` or of a module above.
- One quiet benchmark, the same clean release build of nixpkgs' ripgrep source with nixpkgs'
  toolchain, run unchanged on the Mac and in a guest with nothing else running:
  ```sh
  repo=~/code/hypervisor
  src=$(nix build --inputs-from $repo --no-link --print-out-paths nixpkgs#ripgrep.src)
  dir=$(mktemp -d) && cp -R "$src"/. "$dir" && chmod -R u+w "$dir" && cd "$dir" && uptime
  nix shell --inputs-from $repo nixpkgs#hyperfine -c nix develop --inputs-from $repo nixpkgs#ripgrep \
    -c sh -c 'cargo fetch --locked && hyperfine --runs 3 --prepare "cargo clean" "cargo build --release --locked --offline"'
  ```
- The GPU driver's benchmark, on the Mac with no guest: `nix run .#gpu-replay` replays
  `nix/gpu-replay/heavy.gfxr.zst`, a gfxreconstruct capture of forty frames of Firefox's zink on
  gputest's heavy page, on KosmicKrisp, twice, then once more with a timer
  (`nix/gpu-replay/pass-time.patch`, `KK_PASS_TIME=1`), and prints one line: a frame's wall time
  in the faster of the two, which the replay tool measures after it has loaded the capture's
  state, and the timed run's passes and GPU time a frame. The GPU time is the commits': the timer
  prints each second, as `KKGPU`, the process's commits and the GPU time Metal reports for them,
  by class of commit (the size of its first pass's target and its count of passes), which holds
  for a guest's worker too
  (`--host-env VK_DRIVER_FILES=<the timer build's ICD file> --host-env KK_PASS_TIME=1`). Its
  `KKPASS` lines class the passes by target and load action; a pass's time runs from the end of
  the pass before it, so it is the pass's own only while the GPU is never idle. The wall time
  holds a wait wherever the client polled a submission and found it done, about nineteen a frame,
  so it is the stream's time on one thread, not a frame rate. `VK_DRIVER_FILES` names another
  build of the driver, so a change is measured from an incremental build in seconds. A render
  pass has a fixed cost on the Mac's GPU, 25 to 29 µs in a Metal program whose 288 passes each
  draw one small quad, whatever the target's size and load action, so the pass count is the
  first thing to read: this capture's 281 passes cost 7 ms a frame before they draw. The times
  follow the Mac's load and the GPU's clock, which falls when the CPU cannot keep the GPU busy:
  on an M3 Pro, 2026-12-03, GPU 11.8 ms (the frame's own commit 8.8 ms) and wall 14.5 ms a frame
  at load 5 with the GPU at its highest clock, and GPU 18 to 35 ms and wall 45 to 100 ms a frame
  at load 8 to 13. A capture is taken in the test guest with the layer as `nix/gpu-replay.nix`
  says, so it follows the guest's Mesa.
- The replay draws black frames (`gfxrecon-replay --screenshots`): it has the page's passes,
  draws and submits, and none of its fragment work. Two replays at once run 147 frames/s in all
  at 4 W of GPU power; the same page in a guest holds the GPU at 100% and 12 W for 46 frames/s.
  The replay measures what the driver spends on passes and submits, on the CPU and as the GPU's
  fixed cost of a pass. A page's cost on the GPU is measured in a guest, with the timer and
  `macmon` (GPU frequency, use and power). So the replay tests one thing, in seconds and with
  no guest: a change to how the driver encodes passes, draws and submits shows in its pass
  count and GPU time a frame. Its wall time is one thread's way through the stream with the
  client's waits and its GPU time has no fragment work, so neither is a frame's cost end to
  end and neither has a refresh's 8.3 ms as a target; the heavy page's frame time is its rate
  row's.
- gputest's heavy page is bound by the GPU (measured in a guest, M3 Pro, 3600x2338, 2026-12-04):
  43 to 46 frames/s with the GPU at its highest clock and 12 W, about 20 ms of GPU time a frame.
  WebRender's frame is one commit of about 200 render passes and 86 texture copies that takes
  16.7 ms: for each of the 20 cards on screen with a backdrop filter, two to four copies of
  the tiles under it, five passes on 2048x2048 render-task targets (0.6 ms together), and the
  tiles' passes begun again with their contents loaded. The 64 canvases are another commit of
  65 passes (2.2 ms) and 25 commits of one pass. At 25 to 29 µs a pass before it draws, the
  frame's 290 passes cost 7.3 to 8.4 ms, a 120 Hz refresh's whole time, on any driver that
  gives each of them a Metal pass; none follows another on the same target. The cost is the
  GPU's for any pass: in a Metal program, passes of one small draw each, back to back in one
  command buffer, take 25 to 31 µs a pass on targets of 256x256 to 3600x2338, whether their
  colour is loaded and stored or neither (2026-12-04), so only fewer passes lower it. A native
  `WKWebView` (WebKit, a different renderer) shows the same page at 52 rising to 73 frames/s
  with the GPU as busy, at 6 to 9 W.
- gputest's text page scrolled by its script (`rate-text-script`) misses a refresh where Firefox dispatches a frame callback late (measured
  from its Wayland log, `WAYLAND_DEBUG=1`, the Mac otherwise idle, 2026-12-04): niri sends the
  callbacks 8 ms apart by their own times, Firefox commits 1.8 ms after it dispatches one
  (4.6 ms at the 99th percentile), and two to five times in 8 s it dispatches one 20 to 40 ms
  after the one before. Through each such gap Firefox's main thread runs its own code, in no
  system call (sampled each millisecond: 27 ms of CPU time in a gap of 25 ms), its Renderer
  thread waits, the GPU is idle (a frame is 0.7 ms of its time), and no guest CPU is taken
  away: a guest process that only reads the clock sees no gap over 1 ms.
- gputest's webgl page is three passes over the whole 3600x2338 target a frame, all Firefox's
  (measured in a guest, 2026-12-04): the canvas's draw of 20,000 triangles with a depth
  attachment that is cleared and stored, the copy of the canvas into the buffer Firefox's
  compositor reads, and WebRender's frame. Their GPU time is 2.7 to 6.1 ms a frame (10th to
  90th percentile) with the GPU half busy, so below its highest clock. The same draw in a Metal
  program takes 0.6 to 0.9 ms when drawn back to back, of which storing the depth attachment is
  0.3 ms, and 1.6 ms when drawn once a refresh; the driver's shaders for it are the page's own
  arithmetic. Firefox invalidates the canvas's attachments (`InvalidateFramebuffer`) after its
  copy, once zink's threaded context has ended the canvas's pass with its depth stored: zink
  discards the depth only when the invalidate comes within the pass.
- gputest's terminal page is bound by the guest's CPUs (measured, 9 CPUs, 88 frames/s with the
  Mac otherwise idle): `seq` takes 77% of a CPU, foot's main thread 71% and its nine render
  threads 17% each, the kernel's pty workers 35% together, and niri 27%, which is 3 ms a frame
  to upload the 33.6 MB buffer. niri commits 9.2 ms after a flush, its GPU work (the upload's
  copy and one pass) ends 1.9 ms later, and it flushes 0.2 ms after that. A scroll changes every
  row and niri uploads only the damage (Smithay's `import_shm_buffer`), so the whole buffer is
  the frame's change. A `wl_shm` buffer is guest memory, which the render server cannot import,
  so it reaches the Mac's GPU only as that copy; foot draws only into `wl_shm` buffers, and the
  image has no terminal that draws with the GPU.
- `nix run .#gpu-check`, on the Mac with no guest: `nix/gpu-check/unroll.c` draws three
  flat-shaded triangles with last-vertex provoking from one index range, across a copy into the
  index buffer and a change of vertex offset, reads the target back and exits 0 when each has its
  last vertex's colour.
- Mac (aarch64-darwin), one clone: `/Users/dyl/code/hypervisor`, updated with
  `git pull /Users/dyl/dev/code/hypervisor <branch>` (dev's checkout over SMB). A scratch build:
  `nix run .#install -- --identity /tmp/hv/identity.pem --destination /tmp/hv --identifier local.hypervisor.scratch`.
- A scratch guest: `nix build .#packages.aarch64-linux.scratch` on dev, its `disk.raw` copied to
  the Mac, applied in a directory of its own under `/tmp/hv/<run>/` (a Unix socket's path is at
  most 104 bytes) with the scratch app, which loads its agent in the login session:
  `HYPERVISOR_HOME=/tmp/hv/<run> /tmp/hv/Hypervisor.app/Contents/MacOS/hypervisor apply scratch
  --memory 4GiB --image <disk.raw>`, shown with `… display scratch` and removed with `… delete
  scratch` (the same `HYPERVISOR_HOME`). Agents' labels are the user's, whatever the directory: a
  scratch guest takes a name no guest of the owner's has.

## Mac rules

- Reach the Mac with `locket ssh laptop -- sh -c '…'`.
- The owner's guests run here, this machine among them: never stop, signal or reconfigure their
  launchd agents (`local.hypervisor.guest.<name>`, and the release's own until it moves to them),
  `~/Applications/Hypervisor.app`, `~/.hypervisor` or a guest's disk.
- One scratch guest, replay or probe at a time, under
  `/usr/bin/lockf -t 120 /tmp/hypervisor-mac.lock`, shared with other agents: one attempt, which
  waits up to 120 s, and holds kept short. Builds run without the lock. A scratch guest starts
  only above 25% free memory.
- Test windows open on any screen; no `pkill`/`killall` by name; never change
  System Settings; ask for the owner's hands (permissions, sudo), never assume them.
- Conventional commits on `main`, no attribution trailers.
