# hypervisor

Linux guests on the owner's Mac (M3 Pro, macOS 27) through Virtualization.framework (VZ), in Rust.
One TOML file and one process per guest. README.md is the user's view; behaviour is documented in
rustdoc. BELMONT.md is the interface belmont, which runs the owner's guests, builds against.

## Layout

| Crate | What | Builds on |
|---|---|---|
| `core` | Configuration (`Config`, `Hardware`, the derivations), `plan` (live / at restart / refused, and whether a stop saves and a start restores), `memory` (the limit among peers), the agent `protocol`, `clipboard`'s connection, `input` mapping, `display` (the guest's mode on a screen, the frame mailbox, frame figures) | Linux and Mac |
| `vz` | Everything that touches macOS: `Machine` over objc2-virtualization, the pasteboard, IOKit power, notifications, display windows and the custom GPU device (feature `gpu`) | Mac |
| `hypervisor` | The binary: `run` (one loop: signals, the machine's stop, a 2 s tick; also `plan`), `console`, `connect`; `control` (the socket), `home` (the mount), `forward`, `reconcile`, `clipboard` | Mac (its modules but `run` and `clipboard` test on Linux) |
| `agent` | The guest side: memory figures, sync, clock, battery, notifications, uinput devices, the session clipboard | Linux |
| `devices` | The virtio-gpu device's state machine over rutabaga | Linux and Mac |

`nix/`: `app.nix` (Hypervisor.app, `hypervisor-install`), `guest.nix` (the NixOS guest module),
`scratch.nix` (a scratch guest image), `workspace.nix` (crane).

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
  without the key launchd allows 5 s) and then sends SIGKILL. The home is unmounted. If the file's
  hardware matches the running machine and there is no nested virtualization (`plan::unsaved`),
  the guest is synced and its state saved; the state is restored once, only if the hardware
  record and the disk's inode, size and mtime match (`Saved::restores`). Otherwise the power
  button is pressed. A guest that has not powered off by 45 s, or whose save has not finished by
  49 s, is stopped by force, logged `FORCED STOP` with why.
- Replacing the app (copy to `.new`, `rm -rf`, rename) and renaming in a new file never stop a
  running guest; hardware changes apply at the next start, live properties within 2 s.
- Disk: virtio-blk, caching `cached`, synchronization `full` (a guest flush is an `F_FULLFSYNC`).
  The guest sends no discards: under caching `automatic` the framework handed a running guest
  wrong data after resizes and a 59 GiB fstrim (2026-12-02, dev panicked); not reproduced under
  `cached`, not pinned.
- A guest switch leaves ssh sessions and the home's SMB connection alone: switch-to-configuration
  otherwise stops every changed socket-activated service with its socket, and restarts smbd.
  `hypervisor-ssh@` (belmont sets its `ExecStart`, so every belmont release changes it) and
  `hypervisor-home` have `restartIfChanged = false`; `samba-smbd` has `reloadIfChanged = true`
  (SIGHUP, connections kept; a new binary runs from the next boot).
- The home's mount is checked each tick while held: one the Mac no longer lists is unmounted and
  mounted again (`home::step`).
- Memory: the balloon target is the limit; nothing returns a guest's touched memory to the Mac on
  macOS 27.

## Display

- One borderless window per guest display covers a Mac screen. The GPU device (`devices::gpu`
  over rutabaga and virglrenderer) runs on one renderer thread; a presenter thread per display
  waits for a flushed frame, then for the `CAMetalLayer`'s next drawable, copies the newest frame
  staged by then (the renderer's Metal texture, or a blob's host memory) into it and presents it
  at once; a flush is answered once the GPU has copied its frame.
- A request with `FLAG_FENCE` is answered when the renderer signals its fence, on its context's
  ring (Venus) or the global one (virgl and the device's own 2D work), so a guest's swap throttle
  follows the GPU. virglrenderer's fence thread signals over a pipe on macOS
  (`nix/virglrenderer-fence-pipe.patch`); when it writes to that pipe (a fence ordered after
  query results) `hypervisor-gpu-poll` has the renderer's thread run virglrenderer's poll.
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
- A guest client that renders without waiting for the compositor (glmark2, 1,700 frames/s) fills
  the GPU's queue: the copy waits 27 to 35 ms for the GPU behind the client's frames, as the
  guest compositor's pass does before it, and the layer's drawables at that latency bound the rate.
  virgl gives every guest context one ANGLE command queue.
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
- `renderer = "venus"`: the device offers the Venus capset alone. The guest module's Mesa
  (`nix/mesa.nix`) names zink for such a device and turns off zink's host image copies there:
  under Venus they are a CPU copy on the worker's ring thread, and a staging buffer is memory the
  Mac's GPU copies from. The Mac's render server runs a worker process per context on KosmicKrisp
  (`nix/kosmickrisp.nix`: Mesa main and `nix/kosmickrisp/`), so a driver fault ends one context.
- A CPU-rendered client's buffer reaches the GPU through virgl's texture upload:
  `nix/virglrenderer-upload.patch` gathers the guest's pages into a pixel unpack buffer, which
  ANGLE copies to the texture on the GPU from Metal buffers it reuses: one copy on the renderer
  thread, into memory that is already mapped.

## Build and test

- dev (aarch64-linux): `nix develop`, `nice cargo test --workspace`, and
  `cargo clippy -p vz -p hypervisor --target aarch64-apple-darwin` (add `--features vz/gpu`) to
  type-check the Mac code. Follow `~/.cache/BUILD.md` (one cargo build directory per worktree,
  at most two builds at once).
- Tests are in-process Rust tests of logic: config, plans, protocol framing, device state machines,
  input mapping. macOS-only units run on the Mac with `cargo test -p vz`.
- One quiet benchmark, the same clean release build of nixpkgs' ripgrep source with nixpkgs'
  toolchain, run unchanged on the Mac and in a guest with nothing else running:
  ```sh
  repo=~/code/hypervisor
  src=$(nix build --inputs-from $repo --no-link --print-out-paths nixpkgs#ripgrep.src)
  dir=$(mktemp -d) && cp -R "$src"/. "$dir" && chmod -R u+w "$dir" && cd "$dir" && uptime
  nix shell --inputs-from $repo nixpkgs#hyperfine -c nix develop --inputs-from $repo nixpkgs#ripgrep \
    -c sh -c 'cargo fetch --locked && hyperfine --runs 3 --prepare "cargo clean" "cargo build --release --locked --offline"'
  ```
- Mac (aarch64-darwin), one clone: `/Users/dyl/code/hypervisor`, updated with
  `git pull /Users/dyl/dev/code/hypervisor <branch>` (dev's checkout over SMB). A scratch build:
  `nix run .#install -- --identity /tmp/hv/identity --destination /tmp/hv --identifier local.hypervisor.scratch`.
- A scratch guest: `nix build .#packages.aarch64-linux.scratch` on dev, its `disk.raw` copied to
  the Mac, and a file with `directory` under `/tmp/hv/<run>/` (a Unix socket's path is at most 104
  bytes), run as `HOME=/tmp/hv/<run>/home /tmp/hv/Hypervisor.app/Contents/MacOS/hypervisor run <file>`.

## Mac rules

- Reach the Mac with `belmont ssh laptop -- sh -c '…'`.
- The owner's guest `dev` is this machine: never stop, signal or reconfigure
  `org.nixos.hypervisor-dev`, `~/Applications/Hypervisor.app`, `/var/lib/belmont`, or dev's disk.
- One build or scratch guest at a time, under `/usr/bin/lockf /tmp/hypervisor-mac.lock`, shared
  with other agents; a scratch guest starts only above 25% free memory.
- Windows on the owner's screens for seconds only; no `pkill`/`killall` by name; never change
  System Settings; ask for the owner's hands (permissions, sudo), never assume them.
- Conventional commits on `main`, no attribution trailers.
