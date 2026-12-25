# hypervisor

A Mac app that runs a Linux guest and shows its displays, in Rust over Virtualization.framework (VZ) on
macOS 27. README.md is the user's view and the interface to other programs. Rustdoc says what each
module does.

## Layout

| Crate | What | Builds on |
|---|---|---|
| `core` | What is decided without macOS: `config` (the guest's file and hardware), `input` (which keys are the guest's, the pointer), `display` (modes, the frames' mailbox and its pacing), the agents' `protocol` and `clipboard` | Linux and Mac |
| `devices` | The virtio-gpu device over a `gpu::Renderer`; `gpu::Venus` (feature `gpu`) is rutabaga and virglrenderer | Linux and Mac; `Venus` links on the Mac |
| `vz` | Everything that touches macOS: `Machine`, `Gpu`, `app`, `display` (`window`, `input`, `presenter`), `pasteboard`, power | Mac |
| `hypervisor` | The binary: `guest` (the app's process), `command` (the client), `control` (its socket), `store` (`~/.hypervisor`), `console`, `agent` and `session` (the links to the guest's agents) | Mac; all but `guest` and `session` test on Linux |
| `agent` | The guest's side: clock, battery, uinput devices, the session's clipboard and outputs | Linux |
| `gputest` | The GPU path's checks in a test guest on the Mac; see "Tests in a guest" | Linux |

`nix/`: `app.nix` (Hypervisor.app and its installer), `darwin.nix` and `guest.nix` (the two modules),
`gputest.nix` (the test guest), `workspace.nix` (crane).

## Rules

- Unsafe code only in `vz`, each site with `#[expect(unsafe_code, reason = …)]`.
- Decisions are pure functions in `core`, or in a module of the binary that builds on Linux, with tests.
- An error carries its cause as data, and its message does not repeat it; the binary prints an error and
  its sources on one line (`chain`).
- A line for the log goes through `log!`: `eprintln!` panics where it finds no room, as on a full disk.
- Public Virtualization.framework and AppKit interfaces only. No system settings are changed.
- Comments say what the code does where its name and type don't: no decisions, history or measurements.
- The hypervisor knows of no program that uses it.
- Derived, never configured: cpus (the Mac's less two), the MAC address (`02` and the name's SHA-256), the
  default memory (the Mac's less 2 GiB).
- Every build is signed with a certificate that the user holds, without the hardened runtime, with the one
  entitlement `com.apple.security.virtualization`. macOS then sees one app across releases and keeps its
  permissions: the microphone, asked for when a guest with `sound.input` starts, and Accessibility, for the
  keys that macOS keeps, asked for when a display opens. A test build has a name, a
  bundle identifier and a certificate of its own, and its guests are in `home` beside it, so that nobody opens
  one of them for the app: `scratch`, which takes no focus, no keys from macOS and has a pasteboard of its own, and any other
  name, which behaves as the app does.

## The app

- **One process is one guest**, since virglrenderer starts once in a process. A second guest is a second
  instance of the app. The process holds a lock on the guest's directory: another one for the same guest shows
  the first's displays and ends, or takes over once the first has ended.
- **A disk never runs twice**: Virtualization holds an exclusive lock on it for as long as a machine runs. A lock
  of the app's own would shut its own machine out.
- AppKit has the main thread. The guest's thread (`guest::Running::run`) boots a machine, waits for one
  event, stops the machine and boots the next or ends. Displays, console, control socket and renderer
  outlive a machine, so a restart keeps its windows. The links to the guest's agents live for one boot, on
  a thread that the guest's thread joins.
- Every way to end is AppKit's `terminate:`: Quit, `stop`, SIGTERM, logging out and shutting down. It waits
  until the guest is off. `terminate:` must not be called inside the main queue's work: it runs a loop of
  its own, in which that queue would stand still.
- A stop presses the power button every 5 s, since a guest that boots does not see it at first, and cuts the
  power after 45 s, after a sync through the agent.
- A guest that restarts gets a new machine. VZ restarts a guest in place, and after a kernel panic one hung
  in its firmware. The sign is that the firmware's driver takes the GPU which the kernel's driver let go of
  (`devices::gpu::Gpu::negotiated`); a power-off and `kexec` do not look like that.
- No guest is saved: VZ refuses to save a machine with a custom virtio device.
- The disk has caching `cached` and synchronization `full`. The guest sends no discards: under caching
  `automatic`, VZ gave a guest wrong data after an fstrim. Space that the guest frees stays with it, and so
  does memory that it has touched.
- A guest whose disk image finds no more room on the Mac loses data. It is paused below 4 GiB free, or below
  what the image can still grow by if that is less, and goes on from 5 GiB (`room`). Only what `statvfs`
  counts is room: macOS clears purgeable files when far less is free, and a request that it refuses
  (`F_PREALLOCATE`) does not make it clear any.
- Host and guest meet on virtio-vsock, dialled by the host: 1024 the agent, 1025 the input devices, 1026 the
  session. Everything else is the network: the Mac reaches the guest at its address on VZ's NAT, and by its
  `.local` name if it runs an mDNS responder.

## What a guest may ask of the Mac

The guest is not trusted: a program in it may send any bytes. What it reaches of the Mac is this alone.

| What | The guest may | Rule |
|---|---|---|
| Files | read and write `disk.raw` and its EFI variables | the image's size |
| | append to `console.log` and, by its errors, to `hypervisor.log` | each is emptied past 64 MiB |
| | have its files copied to `~/Downloads/clipboard` | each in a new directory, under its last path component; none that leaves the Mac less than 5 GiB |
| | read the files that the pasteboard held when it last asked for them | by number: it never names a path |
| Pasteboard | read and replace its text, image and files, at any time | shared by design, passwords included |
| Network | reach what the Mac reaches, and the Mac, through VZ's NAT | none; the Mac listens on no vsock port |
| Processes | have one render worker for each GPU context, run as the user without a sandbox | 256 |
| Memory | have the Mac hold 2D resources, blobs and Vulkan memory | 1 GiB of 2D resources; 4096 blobs, 8 GiB of them mapped at once; none for Vulkan memory |
| Screen | draw in the windows that the user opened, and set the pointer's image over them | |
| Input | receive the keys while one of its windows is key, the pointer over them, and, with `sound.input`, the microphone | macOS asks once |
| Power | power off, which ends the app, and restart | |

## Display

- A display is one of the GPU's sixteen scanouts: closed, which the guest sees as a connector with nothing in
  it, or open in one window. Its EDID has one mode, the window's content in pixels at its screen's refresh
  rate, and the identity `HVZ`, `<guest> <n>`, serial `<n>`, by which a compositor keeps its settings.
- The mode is the pixel grid that reaches the panel resampled at most once (`core::display::mode`).
- **Latency before frame rate.** A presenter copies the newest frame into a `CAMetalLayer`'s drawable as soon
  as it is there: 9.5 ms from flush to screen at 120 Hz, where `CAMetalDisplayLink` takes 29 ms. Each view asks
  for its panel's full rate from the guest's input or flush until a quiet second, since a still adaptive panel
  refreshes every 41.7 ms.
- A guest with the kernel patch has its flushes answered at the screen's refresh (`F_FLUSH_REFRESH`); without
  it they are answered at the copy, and its frame clock is the kernel's own timer.
- The pointer is the Mac's cursor with the guest's image (`UPDATE_CURSOR`), so it never waits for a frame. Its
  position goes to the guest as an absolute pointer over the compositor's layout, which the session's agent
  reports. Linux shows the cursor plane only to a compositor that sets its hot spot: `nix/niri.nix`.
- Every key is the guest's while its window is key. An event tap hands them over before macOS acts on them, and
  needs Accessibility. Control-Command-F, full screen, is the one shortcut that stays the Mac's
  (`core::input::Keyboard`).
- The guest has Vulkan through Venus, on KosmicKrisp on the Mac, and OpenGL through zink on it.
  `nix/mesa.nix` patches Mesa's Wayland WSI: without it a full-screen client's picture is sheared, since its
  row pitch (256 bytes) is not the one that niri imports (16).
- For tests: `HYPERVISOR_TEST_SCREEN=offscreen[:<width>x<height>@<hz>]` opens displays without windows,
  `HYPERVISOR_SNAPSHOT=<file>` writes the next frame as a PNG whenever the file is missing,
  `HYPERVISOR_RECORD=<file>` records what the presenters see, for `gputest`, and
  `HYPERVISOR_OVERLAY=1` shows and logs each second's figures.

## Tests in a guest

`gputest` (`nix develop -c cargo run --release -p gputest -- <command>`) tests the whole path from the guest's programs
to the Mac's screen in a test guest on the Mac, and prints a table: a check, its verdict, its seconds, and what it saw
or measured.

- `change`, the test after a change, a minute: for the driver stack, the device, the presenter or the guest module.
- `merge`, the test before a merge, some minutes.
- `benchmark`, as needed, 15 minutes: glmark2, vkmark and MotionMark as their authors released them, at the length of
  their published scores, and fio on the guest's disk.

| Check | In | Passes if |
|---|---|---|
| `start` | both | no unit of the guest failed in its start, and programs get OpenGL 4.6 and ES 3.2 on the Mac's GPU |
| `firefox-fullscreen` | both | the display's snapshot holds every pixel of `guest/pattern.html` |
| `scroll` | both | Firefox shows frames as the wheel scrolls a long text page |
| `gpu-check` | `merge` | on the Mac without a guest: the draws of `nix/gpu-check` are right |
| `gl` | `merge` | the piglit tests that `guest/gl.toml` names fail only as in `guest/gl-fails.txt`, now and then as in `guest/gl-flakes.txt`, and no more are skipped |
| `vk-copy` | `merge` | so do dEQP-VK's copies, with `guest/vk-copy-fails.txt` |
| `firefox-windowed` | `merge` | as full screen, in a window of an odd width |
| `keys` | `merge` | a terminal answered every key typed with a frame before the next key was due |
| `idle` | `merge` | it ran: what a guest without windows costs the Mac |
| `clipboard` | `merge` | text, a picture and a file arrive both ways, and a hostile guest gets no file of the Mac's |
| `displays` | `merge` | niri follows displays as they open and close, and a click lands on the display it was made on |

- `scroll`, `keys` and `idle` measure 5 s of the presenter's recording and of the Mac's processes: average fps, the
  average of the slowest 1 % of frames, the frame time, the times from input to flush and from flush to screen, CPUs,
  and the app's memory. They fail if a class of the kernel's objects grew with the frames. `MEASURED UNDER LOAD` says
  that the rest of the Mac kept more than two CPUs busy: such a figure is not to be compared.
- The display is offscreen, at 3600x2338 and 120 Hz, and shows what the guest and the GPU path deliver without the
  window server. `--window` opens a window of the scratch app instead: only on a Mac that nobody has touched for 15
  minutes, and until somebody does. The layer's drawables, and what they hold of the kernel's, exist only there.
- `--only <check>` runs one check, `--keep` leaves the guest up for the next run, `--host-env VAR=value` is for the
  app and the render server it starts: `VK_DRIVER_FILES=<icd.json>` there tests another build of the Mac's driver.
- `mac/mac.sh` is what a run does on the Mac, in `~/Library/Caches/hypervisor-scratch`; `guest/guest.sh` what it does
  in the guest. The guest ends 20 min after its start whatever becomes of the run. A picture that differs is kept in
  `$TMPDIR`.

## Build and test

- Build on Linux (aarch64) in the flake's shell, one worktree per branch. A branch's gate: `cargo fmt
  --check`, `cargo clippy --workspace --all-targets`, `cargo clippy -p vz -p hypervisor --target
  aarch64-apple-darwin` (the Mac's code, type-checked) and `cargo test --workspace`.
- What touches macOS has no tests: what it decides is a function of `core` or `devices`.
- The scratch app, on the Mac in a copy of the tree under a directory `$S` of your own: `nix run
  "path:$PWD#install" -- --identity $S/identity.pem --destination $S --test scratch`.
- The test guest by hand: `gputest change --only start --keep` leaves it up, and `ssh -F crates/gputest/mac/ssh_config
  gputest` is a root shell in it. Its home on the Mac is `~/Library/Caches/hypervisor-scratch/home`. A Unix socket's
  path is at most 104 bytes.

## Mac rules

- People's own guests run on the Mac, and this machine may be one: never stop, signal or reconfigure them,
  `~/Applications/Hypervisor.app` or `~/.hypervisor`. Stop only what you started, by its PID, and remove what
  you made.
- One scratch guest, replay or probe at a time, under `/usr/bin/lockf -t 120 /tmp/hypervisor-mac.lock`, and
  only above 25% free memory. Builds run without the lock.
- Someone may be using the screen: test offscreen, take no focus, and ask for what needs a permission.
- Conventional commits, no attribution trailers.
