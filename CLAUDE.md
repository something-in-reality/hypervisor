# hypervisor

Linux guests on the owner's Mac (M3 Pro, macOS 27) through Virtualization.framework (VZ), in Rust.
One TOML file and one process per guest. README.md is the user's view; behaviour is documented in
rustdoc. "Interface" below is what locket, which runs the owner's guests, builds against.

## Layout

| Crate | What | Builds on |
|---|---|---|
| `core` | Configuration (`Config`, `Hardware`, the derivations), `plan` (live / at restart / refused, and whether a stop saves and a start restores), `memory` (the limit among peers), the agent `protocol`, `clipboard`'s connection, `input` mapping, `display` (the guest's mode on a screen, the frame mailbox, frame figures) | Linux and Mac |
| `vz` | Everything that touches macOS: `Machine` over objc2-virtualization, the pasteboard, IOKit power, notifications, display windows and the custom GPU device (feature `gpu`) | Mac |
| `hypervisor` | The binary: `run` (one wait for a signal or the machine's stop, beside a 2 s tick on its own thread; also `plan`), `console`, `connect`; `stop` (a stop's sequence within 50 s), `saved` (the saved state and its record), `agent` (the tick's exchange with the guest), `ticker` (the tick's thread), `control` (the socket), `home` (the mount), `forward`, `reconcile`, `clipboard` | Mac (its modules but `run` and `clipboard` test on Linux) |
| `agent` | The guest side: sync, clock, battery, notifications, uinput devices, the session clipboard | Linux |
| `gputest` | The GPU path's checks in a test guest on the Mac, run from dev (`cargo run --release -p gputest -- change`), one table; see "GPU tests" | Linux |
| `devices` | The virtio-gpu device's state machine over a `gpu::Renderer`, tested with a recording one; `gpu::Venus` (feature `gpu`) is rutabaga and virglrenderer | Linux and Mac; `Venus` links on the Mac |

`nix/`: `app.nix` (Hypervisor.app, `hypervisor-install`), `guest.nix` (the NixOS guest module),
`scratch.nix` (a scratch guest image), `gputest.nix` (the GPU test guest), `workspace.nix` (crane).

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
  1026 session clipboard, 445 the home over SMB; `[[forward]]` reaches any other port.
- Stop (SIGTERM) ends within 50 s, because launchd caps `ExitTimeOut` at 60 s (the agent sets 60;
  without the key launchd allows 5 s) and then sends SIGKILL. The thread that waits for SIGTERM
  and for the machine's stop does nothing else. The ticks run on a thread of their own
  (`ticker::Ticker`), and what they act on (the machine, the agent's connection, the forwards,
  the home's mount) is the ticker's state: a tick reaches it one act at a time through the
  ticker's `Handle`. The stop ends the ticker, which takes the state away: no act begins after
  that, the home's command that is running is killed, and the end waits up to 6 s for any other
  act (a connection waits 5 s for the guest, the agent 2 s per answer). A tick kept waiting
  outside an act, by a peer or a file, is not waited for and has nothing left to act on.
  `Running` is locked only for a decision, never across a request, a command or a file. The home is unmounted first, within 11 s. If the file's
  hardware matches the running machine, and the machine has neither nested virtualization nor a
  display (`plan::unsaved`), the guest is synced and its state saved; the state is restored once, only if the hardware
  record and the disk's inode, size and mtime match (`Saved::restores`). Otherwise the power
  button is pressed. A guest that has not powered off by 45 s, or whose save has not finished by
  49 s, is stopped by force, logged `FORCED STOP` with why (`stop::stop`). Memory lowered in the
  file is live and is also other hardware: that guest is powered off at its stop and boots with
  the smaller machine, and its plan says so (`Effect::Lowered`). A guest with `displays` is never
  saved: Virtualization.framework refuses the save of a machine with the display's device
  ("Invalid virtual machine configuration. Unsupported custom virtio device in configuration."),
  so its stop presses the power button without trying, and its start, its plan and its stop each
  log why.
- Replacing the app (copy to `.new`, `rm -rf`, rename) and renaming in a new file never stop a
  running guest; hardware changes apply at the next start, live properties within 2 s.
- Disk: virtio-blk, caching `cached`, synchronization `full` (a guest flush is an `F_FULLFSYNC`).
  The guest sends no discards: under caching `automatic` the framework handed a running guest
  wrong data after resizes and a 59 GiB fstrim (2026-12-02, dev panicked); not reproduced under
  `cached`, not pinned.
- A guest switch leaves ssh sessions and the home's SMB connection alone: switch-to-configuration
  otherwise stops every changed socket-activated service with its socket, and restarts smbd.
  `hypervisor-ssh@` (locket sets its `ExecStart`, so every locket release changes it) and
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
  the first step of the stop (`stop::stop`), before the sync, and so before the save pauses the
  machine or the power button is pressed; the forward is held by `run::guest` and closed after
  the stop, whatever becomes of the ticks. It also runs after the ticker's end, so after a
  `mount_smbfs` the end killed has died (waited for 3 s). After the machine stopped by itself
  the same unmount clears a mount without its server (1 s by hand). Before a mount, a file
  system listed at the point is unmounted the same way; a point that cannot be listed with
  nothing mounted there is unmounted by force and listed again. A mount that cannot clear its
  point is tried again after 60 s, then every 5 minutes.
- Memory: the balloon target is the limit; nothing returns a guest's touched memory to the Mac on
  macOS 27.

## Interface

What locket builds against (`nix/darwin/guests.nix` and `nix/nixos/guest.nix` in `~/code/locket`),
as anything else that runs guests would. The hypervisor knows nothing of it.

- **Flake outputs.** `packages.aarch64-darwin.hypervisor` is the unsigned bundle,
  `$out/Applications/Hypervisor.app`, never run from the store: macOS grants the virtualization
  entitlement to the signed copy. `packages.aarch64-darwin.hypervisor-install` installs and
  signs it. `nixosModules.guest` is the guest's side, with the option `hypervisor.home`;
  `packages.aarch64-linux.hypervisor-agent` is what it runs.
- **Install.** `hypervisor-install`, once per activation as the owner's user: it asks nothing
  and uses no keychain. It creates the signing identity when missing, in
  `~/Library/Application Support/hypervisor/identity/` (`key.pem` mode 0600, `cert.pem`; the
  directory 0700), and places `~/Applications/Hypervisor.app` signed with it; it does nothing
  when that build is installed. Losing the identity loses the permissions granted to it.
- **The file.** `<name>.toml`, replaced in one rename, which is the whole of applying a change:
  the running hypervisor reads it within 2 s. Any other key is an error.

  ```toml
  name = "dev"                              # the guest's host name; required
  directory = "/var/lib/locket/guests/dev"  # holds disk.raw; default ~/Library/Application Support/hypervisor/<name>
  disk_size = "200GiB"                      # disk.raw grows to at least this at a start
  memory = "12GiB"                          # the machine's memory; default the Mac's less 2 GiB; at least 2GiB
  home = true                               # the guest's home mounted at ~/<name>; default false
  sound = { output = true, input = true }   # default both false
  nested_virtualization = true              # /dev/kvm in the guest; default false; never saved with it
  rosetta = true                            # x86-64 binaries through Rosetta, where installed; default false
  displays = 1                              # Mac windows, one per guest display; default 0, headless

  [[share]]                                 # a folder of the Mac, a virtiofs device; `read_only` optional
  path = "/Users/dyl/code"

  [[forward]]                               # a TCP listener on the Mac carried to a guest vsock port
  guest = 8080
  listen = "127.0.0.1:8080"

  [[usb]]                                   # a disk image as USB mass storage; `read_only` optional
  image = "/Users/dyl/extra.img"
  ```

  The directory is the owner's. The hypervisor writes `efi-variables`, `machine-identifier`,
  `machine.vzsave`, `machine.json`, `console.log` and `control.sock` in it, and expects
  `disk.raw`: it installs no system.
- **The launchd agent**, one per guest, in the owner's login session (`gui/<uid>`, where
  windows, sound and permission prompts live): `ProgramArguments`
  `~/Applications/Hypervisor.app/Contents/MacOS/hypervisor run <file>`, `RunAtLoad`,
  `KeepAlive.PathState.<directory>/disk.raw`, `ExitTimeOut = 60`, `ProcessType = Interactive`
  (without it launchd throttles the job) and `StandardErrorPath`, which receives all logging.
  A guest that powers itself off ends the process with status 0, and `KeepAlive` starts it
  again. `launchctl bootout` returns while the stop still saves or shuts down: the disk is
  free once the label is gone.
- **A stop and the next start** are the "Stop" invariant above. For whoever writes the disk: a
  saved state is restored only onto a `disk.raw` untouched since, so a deploy that writes the
  disk makes the next start a boot.
- **The guest** imports `nixosModules.guest` and sets `hypervisor.home = "<user>"` (unset, no
  export). `networking.hostName` equals `name`: the SMB share is named for it. The module
  configures `services.samba` itself. Its sshd is the unit `hypervisor-ssh@` behind
  `hypervisor-ssh.socket` (`Accept`, the connection on standard input), with the system's sshd
  configuration and host keys; replacing its `ExecStart` with another `sshd -i` is supported,
  and is what locket does. Its notification server owns `org.freedesktop.Notifications` on
  each session bus, so a guest runs no other. Without the module a guest boots and lacks ssh
  over vsock, the home, the clock step after a restore, and the rest of "Invariants" that
  names a guest unit.
- **ssh on the Mac.** `hypervisor connect <file> [port]` joins its standard streams to that
  vsock port (default 22), and fails with one line when the guest does not run or does not
  answer:

  ```
  Host dev
    ProxyCommand ~/Applications/Hypervisor.app/Contents/MacOS/hypervisor connect <file>
    Ciphers aes128-gcm@openssh.com
    ServerAliveInterval 15
  ```

  `ServerAliveInterval` ends a session to a guest that panicked or was reset: a vsock
  connection to it does not close by itself. The log has a line for each connection that ends:
  `a connection to port 22 ended after <s> s: ssh closed it`, `the guest closed it`, or
  `` `hypervisor connect` ended without closing it``.
- **`hypervisor plan <file>`** prints a line per changed property, `<property> <old> -> <new>`
  then `live`, `at restart`, `reduced: <why>` or `refused: <why>`; no such line when nothing
  changes; `<name> starts` when the guest does not run. It exits 1 when a line is refused, and
  a running hypervisor applies nothing of a refused file. A line `at restart` is a change that
  needs the guest restarted. Two lines about memory:
  - `memory 16GiB -> 14GiB live: the next stop powers off instead of saving`, for as long as
    the file asks for less than the machine was started with (after `reduced: <why>` the same
    words follow a `;`);
  - `memory 8GiB -> 1GiB refused: below the minimum 2GiB`, for a file that asks for less than
    a guest runs with: a running guest keeps the memory it has, and none starts. A stop under a
    refused file saves the machine as it runs (`Running::asked`).

  After these, a file whose machine no stop saves has the line `a stop powers off instead of
  saving: <why>`, changed or not: `a machine with a display cannot be saved` or `a machine with
  nested virtualization cannot be restored`. `hypervisor run` logs the same at the start, and
  the stop logs `stopping: asking the guest to power off (<why>)`.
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

## Displays as windows (design, not built)

This section is the design the next display work builds; "Display" below describes the code as it
is. When a step lands, its paragraph moves into "Display" in the present tense.

### The model

- Every guest has the GPU device, with the sixteen scanouts virtio-gpu allows
  (`VIRTIO_GPU_MAX_SCANOUTS`). The file has no key for it: `displays` goes, and nothing says how
  many windows are open or whether there may be any.
- No guest is saved. Virtualization.framework refuses to save a machine with the device, so a stop
  powers the guest off and a start boots it.
- A **display** is one scanout. It is either off, which the guest sees as a connector with nothing
  plugged in, or shown in exactly one Mac window. Opening a window plugs the display in; closing
  the window unplugs it. The guest keeps running with every display off.
- The window is an ordinary one: titled, resizable, movable, miniaturizable, with macOS's own full
  screen. Its title is `<guest> <n>`. Nothing chooses a screen for it.
- The display's mode is the window's content size in pixels. The guest learns it as virtio-gpu
  defines: the device raises `VIRTIO_GPU_EVENT_DISPLAY`, and the guest reads the display's enabled
  flag and its EDID. The EDID carries one mode at the refresh rate of the screen the window is on,
  the physical size that mode covers on that screen (so the guest's compositor derives its scale),
  and an identity per display: the serial number is the scanout's index and the name is the
  window's title. The identity is how a compositor tells two displays of one guest apart and keeps
  its settings for each.
- The mode changes when a resize ends (`windowDidEndLiveResize`), when the window enters or leaves
  full screen, and when it moves to a screen of another scale or refresh rate. During a drag the
  layer scales the last frame. The rule in "Display" for the pixel grid (resampled at most once)
  applies to the window's size as it does to a screen's.
- In the guest, niri is one compositor with one output per open display. Its own bindings move
  focus, windows and workspaces between outputs.
- A new window opens as macOS places a document window: its content two thirds of the visible
  frame of the screen with the key window, cascaded from the last one.

### Control

- The control socket gains one request beside `State`, `Console` and `Connect`:
  `Display(Open | Close { display } | List)`. `Open` plugs in the lowest display that is off and
  answers its index; `Close` unplugs one; `List` answers each open display's index, mode and
  screen. A window's close button is `Close` for its display.
- `hypervisor display <guest> [open | close <n> | list]`, `open` by default, finds the guest by
  name among the running ones (`<running>/<name>`, as `peers` does) and sends the request. It
  fails with one line when the guest does not run.
- The app is an accessory, without a Dock icon, while no display is open, and regular while one
  is. `Open` activates the app and makes the new window key: the user asked for it at that moment.
  Nothing else takes focus. A guest's start opens no window.

### Commands

- A running guest is named, not pointed at by its file: `hypervisor list` prints the running
  guests with their open displays; `display`, `console` and `connect` take `<guest>`. `run` and
  `plan` take the file, as what starts a guest and what compares a candidate do. `display` shows a
  guest, `console` is its serial console for a guest that does not answer otherwise, and `connect`
  is the transport another program's ssh runs over (locket's `locket ssh`), not a way in of its
  own. There is no interactive mode: each command is one request on a guest's control socket, so anything else on
  the Mac (a shell alias, a launcher, a key binding) is a caller of the same.

### The guest

What `nixosModules.guest` provides for the device: its side of the model and nothing a user
chooses.

- The device's driver stack: Mesa with Venus and zink, as in "Display", and the kernel with the
  patch of "Timing".
- `hypervisor-agent input` (vsock 1025): the keyboard and the one absolute pointer, uinput.
- `hypervisor-agent session` (vsock 1026, in a graphical session): the clipboard, and the
  outputs' geometry by which the pointer is placed.
- The package of niri with the cursor plane's hot spot, as the default `programs.niri.package`.

Which compositor and applications the guest runs is the guest's own configuration. A guest with
the device and no compositor shows its console in a window. Nothing in the guest is configured
per display, and nothing in it names a count of displays.

### Input

- The pointer is the Mac's cursor, as now, and goes to the guest as one absolute pointer. Its
  position is given to the agent as a display's index and a point within that display; the agent's
  session side places it by that output's geometry in the compositor's layout, read over Wayland
  (`wl_output` and `xdg-output`, matched by the EDID's serial). So the pointer is right wherever
  the compositor puts an output, and a display that opens or closes moves nothing else.
- A view tracks the pointer whenever the cursor is over it, key window or not
  (`NSTrackingArea`, active always).
- Keys go to the guest while one of its windows is key. Capturing the system's keys (the tap) is
  explicit and is released by the chord, as now, and is one state per guest, not per window.

### Presentation

- A presenter per open display, created with its window and ended with it. What a presenter does
  with a frame is unchanged.

### Timing

- The guest's frame clock is the Mac screen's. The device offers a feature bit; a guest kernel
  that accepts it fences the flush of every primary plane, does not wait for it in the commit,
  and sends the commit's flip event when the device answers that flush. The vblank timer stays
  for clients that wait on vblanks. This is the shape of the patch posted to dri-devel as
  "drm/virtgpu: Make vblank event dependent on the external sync" (v4, 2025, not merged), which
  does it for imported buffers; the guest module carries it in `boot.kernelPatches`.
- A kernel without the patch does not accept the bit and keeps the timer's events: the device's
  answers move nothing it waits on, so such a guest behaves as "Display" measures today.
- A presenter answers a display's fenced flushes at the first display-link tick after their frame
  is copied: one answer per refresh of the window's screen, in its phase. Presentation stays on
  arrival; only the answer moves, so flush to screen is not the display-link presenter's 29 ms.
- An answer is never later than one period of the display's mode after the copy. A window that is
  occluded or miniaturized answers at that deadline, and a display on the offscreen screen on that
  screen's clock, so a guest is never held by a window nobody sees.
- Two displays on screens of different rates are each paced by their own screen.
- QEMU answers a GL scanout's flush when its UI has shown it (`virtio_gpu_handle_gl_flushed`);
  this is the same idiom with the answer on the display's tick.

### What goes

- `displays` in the file, `Hardware`'s display count, and "one borderless window covers a screen".
- Saving and restoring: `saved`, `machine.vzsave` and `machine.json`, `plan::unsaved` and the
  plan's lines about a stop, the stop's sync-and-save branch and its 49 s limit, and the clock step
  after a restore.
- The click that covers the screen again, and the release chord's uncover.
- `HYPERVISOR_TEST_SCREEN=built-in`: a scratch guest's display is an ordinary window opened without
  activation. `offscreen` stays, as the display without a window that tests run on.
- The pointer's axes spanning the displays left to right.

### The path

Each step lands with its tests green; the next starts from it.

| Step | What | Checkpoint |
|---|---|---|
| 1 | `devices`: sixteen scanouts, each on or off; per-display EDID with identity; the display event on a change | Device tests on Linux: a driver sees a display plugged in, its mode changed, unplugged |
| 2 | `gputest`, offscreen, the Mac's screen untouched: niri starts with every display off; a display plugged in becomes an output; a changed mode is followed; a second display is a second output; unplugged, its windows move | The table's new rows pass. A row that fails here changes the model before any window is written (a display niri needs at start stays on without a window, on the offscreen presenter) |
| 3 | `vz`: windows and presenters made and ended with their displays; the ordinary window; resize, full screen and screen change set the mode | A scratch guest on the built-in panel: open, resize, full screen, close, open two |
| 4 | The `Display` request, `hypervisor display` and `list`, commands by guest name, the app's presence; `displays` leaves the file; saving and restoring are deleted | `hypervisor display <guest>` opens a window on a running guest; the guest runs on after the last closes |
| 5 | The pointer by output geometry; tracking over a window that is not key | Two displays arranged in niri against their order: the pointer lands where the cursor is |
| 6 | Timing on the host: the feature bit, the answering rule (tick or deadline) in `core::display`, the offscreen presenter answering on its clock | Replay tests on Linux; an unpatched gputest guest keeps today's figures, offscreen |
| 7 | The guest kernel patch | A patched gputest guest, offscreen at 60 and at 120 Hz, flushes exactly that many times a second |
| 8 | The window presenter answers at the link's tick | Terminal and webgl pages on the built-in panel against the figures in "Display": flushes a refresh apart; flush to screen in a window and in full screen; an occluded window holds nothing; two screens of different rates |

Not verified, and what steps 2, 5, 7 and 8 are for: that niri runs with no output and takes one
later, that it follows a connector's changed preferred mode without being told, that it places an
absolute pointer over the whole layout, that an interrupt reaches an idle guest CPU sooner than
its own timer does, and what a composited window adds to flush to screen.

## Display

- One borderless window per guest display covers a Mac screen. The GPU device (`devices::gpu`
  over rutabaga and virglrenderer) runs on one renderer thread; a presenter thread per display
  waits for a flushed frame, then for the `CAMetalLayer`'s next drawable, copies the newest frame
  staged by then (a blob's host memory, or a 2D resource's pixels) into it and presents it at
  once; a flush is answered once the GPU has copied its frame. A Linux guest's kernel waits for
  that answer only where the flushed resource is a guest blob, which this device's guests do not
  flush: their frame clock is the kernel's own vblank timer at the mode's refresh rate (Linux
  6.19 on), which no answer moves. The timer sends the flip event and the compositor commits
  its next frame once it has both that event and a new picture, so a flush follows the later of
  the two: 120.0 flushes a second while pictures come early, the client's own period when they
  come late (measured, Linux 7.3 under niri).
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
  panel's scaled mode) gives each guest display that mode and no window: no screen, focus or
  pointer is touched, and runs go on with the Mac's screen locked. The presenter copies frames
  into textures as into a layer's drawables, one frame a refresh of its own clock
  (`core::display::offscreen`), records them, answers flushes and offers snapshots the same way.
  A guest on a test screen, offscreen or `built-in`, is a scratch guest (`core::display::scratch`):
  it takes nothing of the owner's login session, so it has no clipboard and its notifications are
  logged, not shown.
  Input reaches such a guest through `hypervisor connect <file> 1025`.
- A guest client that renders without waiting for the compositor (glmark2, 1,700 frames/s) fills
  the GPU's queue: the copy waits 27 to 35 ms for the GPU behind the client's frames, as the
  guest compositor's pass does before it, and the layer's drawables at that latency bound the rate.
- `vz::display` is `window` (the window and the guest's display as it shows it), `presenter`
  (the layer, the frames' mailbox and the thread) and `input` (the view, the key tap, the
  cursor); what they decide without macOS is `core::display`, tested on Linux. Every 5 s of
  frames a presenter logs their rate and, as mean/max, flush to drawable, the copy's wait for
  the GPU, the copy, and flush to screen. The threads between a key and its frame are spawned
  by `qos::interactive`.
- The windows open while the app is an accessory (macOS shows a regular app's windows only once
  it has been active, and refuses activation while the user types); then the app becomes
  regular and asks for activation once. Scratch guests stay accessories on the built-in panel.
- The guest's mode is the pixel grid that reaches the panel resampled at most once: the panel's
  native mode where the screen's backing store is a whole multiple of it (the layer draws each
  guest pixel as a block, which macOS scales back exactly), else the backing store's size, drawn
  1:1 (a scaled mode, which macOS resamples once for every app). The layer is tagged sRGB. The
  guest's compositor picks its scale from the panel's size in the EDID.
- The pointer is the Mac's cursor. Its position over the view goes to the guest as an absolute
  pointer (`hypervisor pointer`, uinput; axes span the displays left to right) with buttons and
  high-resolution wheels; macOS's scrolling, momentum included, is the wheel. Its image over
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
- Each run starts the guest from a clone of the image, offscreen (`HYPERVISOR_TEST_SCREEN`), under
  the Mac's lock, and stops it by its own pid; the Mac stops a guest 300 s after its start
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
  `cargo clippy -p vz -p hypervisor --target aarch64-apple-darwin --features vz/gpu` (the Mac
  code, type-checked on dev: rutabaga's build script asks pkg-config for virglrenderer, which the
  shell answers for that target with the version alone) and `cargo test --workspace`.
- Tests are in-process Rust tests of logic, with property tests (proptest) where a law holds:
  configuration and its errors, plans, the memory limit, a stop's sequence and budget, the saved
  state, the agent's exchange and wire, reconcile, the control socket, forwards, the console, the
  clipboard's connection, input mapping, the display's model. The suite runs in under a second. What
  touches Virtualization.framework, AppKit or IOKit (`vz`, and `run` and `clipboard` of the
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
  `nix run .#install -- --identity /tmp/hv/identity --destination /tmp/hv --identifier local.hypervisor.scratch`.
- A scratch guest: `nix build .#packages.aarch64-linux.scratch` on dev, its `disk.raw` copied to
  the Mac, and a file with `directory` under `/tmp/hv/<run>/` (a Unix socket's path is at most 104
  bytes), run as `HOME=/tmp/hv/<run>/home /tmp/hv/Hypervisor.app/Contents/MacOS/hypervisor run <file>`.

## Mac rules

- Reach the Mac with `locket ssh laptop -- sh -c '…'`.
- The owner's guest `dev` is this machine: never stop, signal or reconfigure
  `org.nixos.hypervisor-dev`, `~/Applications/Hypervisor.app`, the guests' directory
  (`/var/lib/locket/guests`; `/var/lib/belmont/guests` while the Mac has belmont's release), or
  dev's disk.
- One scratch guest, replay or probe at a time, under
  `/usr/bin/lockf -t 120 /tmp/hypervisor-mac.lock`, shared with other agents: one attempt, which
  waits up to 120 s, and holds kept short. Builds run without the lock, at background priority
  with at most 4 jobs. A scratch guest starts only above 25% free memory.
- Windows on the owner's screens for seconds only; no `pkill`/`killall` by name; never change
  System Settings; ask for the owner's hands (permissions, sudo), never assume them.
- Conventional commits on `main`, no attribution trailers.
