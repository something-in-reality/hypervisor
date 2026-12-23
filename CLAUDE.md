# hypervisor

A Mac app that runs a Linux guest and shows its displays, in Rust over Virtualization.framework (VZ) on
macOS 27. README.md is the user's view and the interface to other programs. Rustdoc says what each
module does.

## Layout

| Crate | What | Builds on |
|---|---|---|
| `core` | What is decided without macOS: `config` (the guest's file and hardware), `input` (which keys are the guest's, the pointer), `display` (modes, the frames' mailbox, pacing, replay), the agents' `protocol` and `clipboard` | Linux and Mac |
| `devices` | The virtio-gpu device over a `gpu::Renderer`; `gpu::Venus` (feature `gpu`) is rutabaga and virglrenderer | Linux and Mac; `Venus` links on the Mac |
| `vz` | Everything that touches macOS: `Machine`, `Gpu`, `app`, `display` (`window`, `input`, `presenter`), `pasteboard`, power | Mac |
| `hypervisor` | The binary: `guest` (the app's process), `command` (the client), `control` (its socket), `store` (`~/.hypervisor`), `console`, `agent` and `session` (the links to the guest's agents) | Mac; all but `guest` and `session` test on Linux |
| `agent` | The guest's side: clock, battery, uinput devices, the session's clipboard and outputs | Linux |
| `gputest` | The GPU path's checks in a test guest on the Mac; see "GPU tests" | Linux |

`nix/`: `app.nix` (Hypervisor.app and its installer), `darwin.nix` and `guest.nix` (the two modules),
`scratch*.nix` and `gputest.nix` (test images), `workspace.nix` (crane).

## Rules

- Unsafe code only in `vz`, each site with `#[expect(unsafe_code, reason = …)]`.
- Decisions are pure functions in `core`, or in a module of the binary that builds on Linux, with tests.
- An error carries its cause as data, and its message does not repeat it; the binary prints an error and
  its sources on one line (`chain`).
- Public Virtualization.framework and AppKit interfaces only. No system settings are changed.
- Comments say what the code does where its name and type don't: no decisions, history or measurements.
- The hypervisor knows of no program that uses it.
- Derived, never configured: cpus (the Mac's less two), the MAC address (`02` and the name's SHA-256), the
  default memory (the Mac's less 2 GiB), nested virtualization (on where the Mac has it).
- Every build is signed with a certificate that the user holds, without the hardened runtime, with the one
  entitlement `com.apple.security.virtualization`. macOS then sees one app across releases and keeps its
  permissions: the microphone, asked for when a guest with `sound.input` starts, and Accessibility, for the
  keys that macOS keeps, asked for when a display opens. A test build has a name, a
  bundle identifier and a certificate of its own, and its guests are in `home` beside it, so that nobody opens
  one of them for the app: `scratch`, which takes no focus, no keys from macOS and no pasteboard, and any other
  name, which behaves as the app does.

## The app

- **One process is one guest**, since virglrenderer starts once in a process. A second guest is a second
  instance of the app.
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
- Host and guest meet on virtio-vsock, dialled by the host: 1024 the agent, 1025 the input devices, 1026 the
  session. Everything else is the network: the Mac reaches the guest at its address on VZ's NAT, and by its
  `.local` name if it runs an mDNS responder.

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
- The guest has the keyboard while its window is key, and the pointer with it in full screen. Control and
  Option alone give both back (`core::input::Keyboard`). An event tap hands over the keys before macOS acts on
  them, and needs Accessibility. AppKit has no public call that confines the pointer, so it is put back when it
  leaves the screens that show the guest.
- The guest has Vulkan through Venus, on KosmicKrisp on the Mac, and OpenGL through zink on it.
  `nix/mesa.nix` patches Mesa's Wayland WSI: without it a full-screen client's picture is sheared, since its
  row pitch (256 bytes) is not the one that niri imports (16).
- For tests: `HYPERVISOR_TEST_SCREEN=offscreen[:<width>x<height>@<hz>]` opens displays without windows,
  `HYPERVISOR_SNAPSHOT=<file>` writes the next frame as a PNG whenever the file is missing,
  `HYPERVISOR_RECORD=<file>` records what the presenters see for `core::display::replay`, and
  `HYPERVISOR_OVERLAY=1` shows and logs each second's figures.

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

- Build on Linux (aarch64) in the flake's shell, one worktree per branch. A branch's gate: `cargo fmt
  --check`, `cargo clippy --workspace --all-targets`, `cargo clippy -p vz -p hypervisor --target
  aarch64-apple-darwin` (the Mac's code, type-checked) and `cargo test --workspace`.
- What touches macOS has no tests: what it decides is a function of `core` or `devices`.
- The scratch app, on the Mac in a copy of the tree under a directory `$S` of your own: `nix run
  "path:$PWD#install" -- --identity $S/identity.pem --destination $S --test scratch`.
- A scratch guest: build `.#packages.aarch64-linux.scratch` (or `scratch-display`, with niri), copy its
  `disk.raw` to `$S/home/scratch/` with mode 600, write a small `memory` and no sound into `config.toml`, and
  run `HYPERVISOR_TEST_SCREEN=offscreen "$S/Hypervisor Scratch.app/Contents/MacOS/hypervisor" start scratch`.
  It answers as `scratch.local`, where root logs in
  over ssh with an empty password. A Unix socket's path is at most 104 bytes.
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

## Mac rules

- People's own guests run on the Mac, and this machine may be one: never stop, signal or reconfigure them,
  `~/Applications/Hypervisor.app` or `~/.hypervisor`. Stop only what you started, by its PID, and remove what
  you made.
- One scratch guest, replay or probe at a time, under `/usr/bin/lockf -t 120 /tmp/hypervisor-mac.lock`, and
  only above 25% free memory. Builds run without the lock.
- Someone may be using the screen: test offscreen, take no focus, and ask for what needs a permission.
- Conventional commits, no attribution trailers.
