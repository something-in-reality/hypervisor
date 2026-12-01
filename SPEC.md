# hypervisor: specification

This document is the contract that the implementation is built and checked against. It states what
the hypervisor must do (requirements, each with an acceptance check), how it is built (architecture,
at the level of modules and interfaces), in what order (checkpoints), and how the work is steered.
Facts about the platform are taken from the macOS 27.0 SDK and from probes run on the owner's Mac on
2026-12-01 (Appendix A and B). Claims that still need a measurement are marked **to verify**, and
each one has a check that settles it.

## Terms

- **The Mac**: the host, an M3 Pro MacBook Pro (5 performance and 6 efficiency cores, 18 GiB) on
  macOS 27.2.1.
- **The guest**: the Linux virtual machine the owner lives in (`dev`, NixOS, aarch64-linux).
- **The hypervisor**: the program this repository builds. It is one macOS process per guest, which
  uses Virtualization.framework (VZ below) to run the guest.
- **The configuration**: the one TOML file that describes a guest (section "Configuration").
- **The state directory**: `~/Library/Application Support/hypervisor/<name>/`, which holds what the
  hypervisor keeps for one guest: EFI variables, machine identifier, saved machine state, sockets,
  logs.
- **The control socket**: `<state directory>/control.sock`, a Unix socket on which the running
  hypervisor answers `plan`, `apply`, `console` and `snapshot`.
- **The agent**: the process the guest module runs inside the guest. It talks to the hypervisor over
  virtio-vsock.
- **The guest module**: the NixOS module this repository's flake exports for the guest.
- **Live**: applied to the running guest without restarting it. **At next start**: applied the next
  time the guest boots. **Refused**: not applied, with a reason.
- **Check**: an acceptance check. **[auto]** checks run unattended in the test harness. **[owner]**
  checks need the owner's eyes, ears or hands, and the harness asks for them.
- **Scratch guest**: a small NixOS guest the test harness builds and boots. It is never the owner's
  `dev` disk.
- **Checkpoint**: a step of the build plan that ends in something the owner can use and in passing
  checks.

## Open decisions for the owner

1. **Signing identity.**
   - (a) A self-signed code-signing certificate whose key the owner holds.
   - (b) An Apple Developer ID certificate (Apple Developer Program, yearly fee).

   Both keep the designated requirement the same from release to release, so permissions are
   granted once. Option (a) was verified on the Mac: two different builds signed with one scratch
   self-signed certificate had the identical requirement `identifier "…" and certificate root =
   H"…"`, started a virtual machine and used NAT networking.

   What (a) cannot do, both verified or read in the SDK:
   - vmnet's custom networks fail under an untrusted certificate (`vmnet_network_create` returned
     1001 under it, and 1000, success, under an ad-hoc signature).
   - USB passthrough requires `com.apple.developer.accessory-access.usb`, a restricted entitlement
     that Apple grants only through a provisioning profile.

   **Recommendation: (a).** LAN reachability is designed without vmnet (requirement R11.2), so (a)
   loses only USB passthrough (R16.2). **Cost of choosing (b):** an Apple account and fee, and a key
   in Apple's certificate chain. It gains USB passthrough and vmnet. **Cost of switching later:**
   every permission is granted once more, because the designated requirement changes.

2. **Where the working trees live.** Measured today on `dev`, small-file work on the shared folder
   is 16–20 times slower than on the guest's own disk: 20,000 files are created in 8.05 s on the
   share against 0.51 s on the guest disk, and `git status` takes 35 ms against 7 ms.
   - (a) Keep `~/code` on the guest's disk. Shared folders are then for exchange with Mac
     applications: downloads, documents, media.
   - (b) Keep `~/code` as a shared folder.

   **Recommendation: (a).** **Cost of (a):** Mac applications cannot open the working trees
   directly, and backups of the trees must come from the guest (they are git repositories, so a push
   is the backup). **Cost of (b):** builds and editors pay the small-file penalty all day, and
   whether fsync on a share reaches the Mac's disk is in doubt (R9.4).

Everything else is decided below. Each decision gives its reason, and Appendix C lists the
alternatives the SDK rules out.

## Decisions made

- **Virtualization.framework, not a VMM of our own.** Every requirement below maps to a VZ API or to
  a VZ custom virtio device. `VZCustomVirtioDeviceConfiguration` (macOS 27.0) lets this process
  implement any virtio device, and the probe validated custom devices of type GPU, balloon, input
  and memory. No requirement needs Hypervisor.framework directly.
- **Rust, one language.** The host binary uses objc2 for Virtualization.framework, AppKit and
  AVFoundation. The macOS 27 classes that objc2-virtualization 0.3.2 lacks are declared in the crate
  with objc2's `extern_class!` and `extern_methods!`, about a dozen classes, until the published
  crate includes them.
  - The custom virtio devices are byte-level protocol code. The GPU path's host library,
    rutabaga_gfx, is Rust.
  - Nix builds and links against the macOS 27.0 SDK (`apple-sdk_27` in nixpkgs, verified by building
    a probe). The Swift toolchain on the Mac (Command Line Tools, Swift 6.2.4) is older than the SDK's
    Swift 6.4 interfaces, and its linker cannot read the 27.0 SDK's stubs.
  - The only Swift-only APIs, DiskImageKit and `VZVirtualMachineViewAdaptor`, are not needed:
    - ASIF images can be created with `diskutil image create` and opened with
      `VZDiskImageStorageDeviceAttachment`'s URL initializer (verified).
    - Snapshots use APFS clones.
  - The owner reads Rust.
- **One process per guest, a launchd agent in the owner's login session, packaged as an application
  bundle.** Windows, sound and permission prompts belong to the login session, and macOS asks for
  permissions per bundle identifier. The bundle identifier is `local.hypervisor`. The launchd label
  is `local.hypervisor.<name>`.
- **One configuration file, TOML.** Rust reads it with serde. Nix writes it with
  `pkgs.formats.toml`. The same reconciliation function handles starting and running: starting is
  reconciling against no running guest.
- **Derived, not configured:**
  - the CPU count (every core of the Mac);
  - the memory ceiling (`VZVirtualMachineConfiguration.maximumAllowedMemorySize`, 18,432 MiB on this
    Mac);
  - the state directory;
  - the balloon target (computed from measurements every few seconds);
  - whether to restore saved state (only when the saved hardware matches the configuration).
- **The guest reaches nothing on the Mac and the Mac reaches the guest through one mechanism:
  virtio-vsock.** This covers ssh (systemd 262 in the guest already runs `systemd-ssh-generator`,
  which listens on vsock port 22), the agent, and LAN port forwards.
- **The display is one Mac window per guest display, normally full screen.** niri is the window
  manager. Guest windows are not mapped to separate Mac windows, because that would put two window
  managers in charge of one desktop.
- **The clipboard goes through the agent, not VZ's SPICE agent port.** `VZSpiceAgentPortAttachment`
  exposes only an on/off `sharesClipboard` with no control over formats, and needs spice-vdagent in
  the guest. The agent carries text, images and files over the one channel the guest already has.
- **Key remapping happens only in the guest** (xkb options in niri, or keyd). The hypervisor
  forwards raw key codes and never remaps.

## Requirements

The areas are ranked by how much living in the guest depends on them. Each requirement is a numbered
statement followed by its check. Baseline figures are today's measurements of `dev` under vfkit
(Appendix D).

### R1. Reach and recovery

- **R1.1** The Mac reaches the guest's ssh over vsock through a Unix socket, without the relay.
  - Check [auto]: `time ssh -o ControlMaster=no -o ProxyCommand='nc -U <state>/forward/22.sock'
    guest true` completes in under 100 ms (today 1.5 s through the relay).
- **R1.2** Data moves over the vsock channel at a useful rate.
  - Check [auto]: `ssh … 'head -c 4G /dev/zero' > /dev/null` sustains at least 500 MiB/s.
- **R1.3** A serial console reaches a login prompt when the graphical session, the network or the
  agent is down.
  - Check [auto]: with niri stopped and the network interface down in the guest, `hypervisor console
    <cfg>` shows `login:`, and a login there succeeds.
  - The console is also written to `<state>/console.log`.
- **R1.4** A guest kernel panic recovers without the owner.
  - Check [auto]: `echo c > /proc/sysrq-trigger` in the scratch guest. Within 60 s the agent reports
    a new boot ID, and `systemctl is-system-running` answers `running`.
- **R1.5** A hypervisor crash recovers without the owner.
  - Check [auto]: `kill -9` the hypervisor process. launchd restarts it, and within 60 s the guest
    has booted again with a clean root file system (`journalctl -b -1` shows no fsck repair beyond
    journal replay).
- **R1.6** Boot is quick.
  - Check [auto]: from `hypervisor run` to the agent's first message is at most 10 s on a cold boot,
    and at most 5 s when restoring saved state.
  - The harness first measures vfkit's cold boot of the same scratch guest as the baseline, and
    reports both figures.

### R2. Identity and permissions

- **R2.1** Every release carries the same bundle identifier and the same designated requirement.
  - Check [auto]: for two builds from different commits, `codesign -d -r- Hypervisor.app` prints
    the identical `designated =>` line, and it names a certificate, not a `cdhash`.
- **R2.2** A permission granted once survives three releases.
  - Check [owner]: grant microphone access at the first prompt. Then install three successive
    builds. After each, `arecord -d 3 t.wav` in the guest records sound (RMS above the noise floor
    while the owner speaks) and macOS shows no new prompt.
  - The same holds, as each is introduced, for camera, the "Paste from other apps" pasteboard
    permission (**to verify** that macOS 27 asks for it), folder access under `~/Documents`,
    `~/Downloads` and `~/Desktop`, and notifications.
- **R2.3** The application carries only the entitlements it uses.
  - Check [auto]: `codesign -d --entitlements - Hypervisor.app` lists exactly
    `com.apple.security.virtualization`, plus `com.apple.developer.accessory-access.usb` only if
    open decision 1 is (b).
  - The hardened runtime is off. It is needed only for notarization, and with it the microphone and
    camera would also need entitlements.

### R3. Memory

The platform facts for this area:
- VZ fixes `memorySize` at configuration and offers no memory hot-add.
- `VZVirtioTraditionalMemoryBalloonDevice.targetVirtualMachineMemorySize` is writable while the
  guest runs. The probe set it on a running guest.
- Guest RAM is backed by host memory only once the guest touches it.

So the hypervisor sets `memorySize` to the Mac's maximum (`maximumAllowedMemorySize`) and treats the
configured `memory` as a limit enforced by the balloon. It returns memory the guest does not need by
inflating the balloon.

- **R3.1** The guest can grow to the configured limit, far beyond today's fixed 14 GiB.
  - Check [auto]: with `memory = "16GiB"`, `free -b` in the guest reports a total within 1% of
    16 GiB. If the balloon negotiates `VIRTIO_BALLOON_F_DEFLATE_ON_OOM`, the total does not shrink,
    and the check then uses the total minus the balloon size the agent reports.
- **R3.2** Raising or lowering the limit is live.
  - Check [auto]: change `memory` from 14 GiB to 16 GiB and run `hypervisor apply`. Within 5 s,
    `free` shows the new total; the guest's boot ID is unchanged; and a `sleep infinity` started
    before the change still runs.
- **R3.3** Memory the guest stops using goes back to the Mac.
  - Check [auto]: in the guest, `stress-ng --vm 1 --vm-bytes 10G --vm-keep -t 60s`, then idle.
  - Within 60 s after it ends, the physical footprint of the Virtualization XPC process belonging to
    this hypervisor (`footprint -p <pid>`) falls by at least 7 GiB.
  - `sysctl kern.memorystatus_vm_pressure_level` on the Mac reads 1 (normal).
- **R3.4** Under pressure on the Mac, the guest gives way down to what it cannot free, and never
  below.
  - Check [auto]: with the guest holding 8 GiB of anonymous memory, allocate memory on the Mac until
    the pressure level reaches 2 (warning).
  - Within 30 s the balloon target falls, and the guest is not OOM-killed (`journalctl -k` shows no
    `Out of memory`).
  - When the Mac's allocation is released, the target returns to the limit.
- **R3.5** Five parallel Rust builds no longer run out of memory. This is the observed failure.
  - Check [owner]: in `dev`, five concurrent `cargo build --release` of the owner's workspaces finish
    without the OOM killer.
  - The Mac's memory pressure stays out of the critical level (4) throughout, and is back to normal
    within two minutes after.
- **To verify (experiment E-mem, in checkpoint C2).** Can the hypervisor release a guest page to
  macOS by itself?
  - The test: `madvise(MADV_FREE_REUSABLE)` on the pointer `VZGuestMemoryMapping` gives for that
    page, then check whether the XPC process's footprint falls.
  - If it does, a custom virtio-balloon device with free page reporting (`CONFIG_PAGE_REPORTING=y`
    is already set in the guest kernel) replaces the traditional balloon: freed pages return
    without a controller decision.
  - If it does not, the traditional balloon and the controller stay.

### R4. Display and GPU

Platform facts:
- `VZVirtioGraphicsDeviceConfiguration` allows one scanout per device. The probe refused two
  ("More than one scanout is configured") but accepted two devices.
- The device exposes no 3D or context options.
- `VZGraphicsDisplay.reconfigureWithSizeInPixels:error:` resizes a display while the guest runs.
- A custom virtio-gpu device (device ID 16) with one shared memory region validates. One region is
  the maximum (`maximumAllowedSharedMemoryRegionCount` is 1), and it is the one region Venus needs
  (host-visible memory).

- **R4.1** niri runs full screen at the Mac display's native resolution and scale.
  - Check [auto]: `niri msg outputs` shows the built-in display's pixel size (3024×1964 for full
    screen) and scale 2.
  - Check [owner]: text is crisp at arm's length, with no blur from scaling.
- **R4.2** Resizing the window or leaving full screen resizes the guest output.
  - Check [auto]: after a window resize, `niri msg outputs` reports the new size within 1 s.
- **R4.3** The guest output runs at the Mac display's refresh rate.
  - On the stock device this is **to verify**, because VZ exposes no refresh setting.
  - Check [auto] (custom GPU, C13): while the guest animates continuously, the hypervisor counts
    presented frames per second at no less than the display's rate (120 Hz on this panel) minus 5%.
  - Check [owner]: scrolling a long page in Firefox looks smooth.
- **R4.4** More than one display.
  - Check [auto]: with a second Mac display connected, `displays = 2` gives two niri outputs, each
    in its own full-screen window on its own Mac display.
  - Adding the second display is live once the custom GPU exists (C13), and at next start before it.
- **R4.5** GPU acceleration through Venus (Vulkan over virtio-gpu) on a Metal-backed Vulkan driver
  on the Mac (KosmicKrisp, falling back to MoltenVK).
  - Check [auto]: `vulkaninfo --summary` in the guest names a Venus device on the Apple GPU, and
    `vkcube` runs at the display rate.
  - Check [owner]: Firefox's `about:support` reports hardware WebRender, and a WebGL demo runs
    smoothly.
- **R4.6** A failed or missing display never takes the guest down. This is a design rule, not a
  separate check: R1.3 covers it.

### R5. Keyboard, trackpad and gestures

Platform facts:
- VZ offers `VZUSBKeyboardConfiguration`, `VZUSBScreenCoordinatePointingDeviceConfiguration`, and the
  Mac keyboard and trackpad devices.
- The Mac devices validate on the generic platform, but their headers say that only macOS guests
  recognise them.
- Gestures for a Linux guest therefore need a custom virtio-input device (device ID 18) that reports
  a multitouch touchpad. Linux's `virtio_input` module is present in the guest.

- **R5.1** Every key reaches the guest while its window is focused. This includes Command (as Super),
  Option (as Alt), and the shortcuts macOS normally takes (Command-Tab, Command-Space,
  Command-Q).
  - Check [auto]: synthetic key events sent to the window (`CGEventPost`) are seen in the guest by
    `wev` as the expected Linux key codes.
  - Check [owner]: Command-Tab switches niri windows, not Mac applications.
- **R5.2** One reserved chord, Control-Option-Command-Escape, always returns the keyboard to macOS.
  - Check [owner].
- **R5.3** Key repeat, layout and remapping are guest settings. The hypervisor has no keyboard
  options.
  - Check [auto]: the configuration schema has no keyboard key.
- **R5.4** Trackpad scrolling and gestures arrive as touchpad input.
  - Check [auto]: `libinput list-devices` shows a touchpad with gesture capability.
  - Check [owner]: a three-finger swipe in the window produces `GESTURE_SWIPE_BEGIN` with 3 fingers
    in `libinput debug-events`, and two-finger scrolling in Firefox is smooth.
  - System-wide trackpad gestures that the Mac's settings assign to Mission Control are taken by
    macOS before any application. The owner disables them in System Settings if he wants them in the
    guest; the hypervisor does not change settings.

### R6. Sound

Platform facts:
- `VZVirtioSoundDeviceConfiguration` takes input and output streams.
- `VZHostAudioInputStreamSource` and `VZHostAudioOutputStreamSink` use the Mac's default devices,
  "the same device that AudioQueueNewInput/Output uses".
- There is no runtime API for sound devices, so changes apply at next start.
- The guest has `virtio_snd`.

- **R6.1** Microphone into the guest.
  - Check [owner]: `arecord -f S16_LE -r 48000 -d 3 t.wav` while the owner speaks. The RMS amplitude
    (`sox t.wav -n stat`) is at least 10 times the silent recording's [auto], and the playback is
    intelligible [owner].
- **R6.2** Sound out of the guest.
  - Check [owner]: `aplay t.wav` is heard on the Mac's current output device.
  - Switching the Mac's output to headphones while it plays moves the sound to the headphones
    (**to verify** that VZ follows default-device changes).
- **R6.3** Latency low enough for voice input and calls.
  - Check [auto]: the guest plays a click while recording. The delay between playback start and the
    click's onset in the recording, which travels through the Mac's speaker and microphone, is at
    most 80 ms.
  - The target is provisional: the first measurement is reported, and the owner confirms or changes
    the target.
- **R6.4** The microphone is live only while the guest records.
  - Check [owner]: the Mac's orange microphone indicator is on during `arecord` and off within 2 s
    after it.
- **R6.5** Voice input for Claude Code works in the guest.
  - Check [owner].

### R7. Clipboard

- **R7.1** Text in both directions.
  - Check [auto]: `pbcopy` on the Mac, then `wl-paste` in the guest returns the same bytes within
    500 ms.
  - Check [auto]: `wl-copy` in the guest, then `pbpaste` on the Mac returns the same bytes within
    500 ms.
- **R7.2** Images in both directions.
  - Check [auto]: on the Mac, `osascript -e 'set the clipboard to (read (POSIX file "t.png") as
    «class PNGf»)'`. In the guest, `wl-paste --list-types` includes `image/png`, and
    `wl-paste -t image/png` has the same pixel dimensions.
  - The reverse: `wl-copy -t image/png < t.png`, then `osascript -e 'clipboard info'` lists
    `«class PNGf»`.
  - Check [owner]: a screenshot copied on the Mac pastes into a text box in Firefox in the guest.
- **R7.3** Files in both directions.
  - Check [auto]: a file copied in Finder (`osascript -e 'set the clipboard to POSIX file "…"'`)
    appears in the guest as `text/uri-list`. The file it names is readable in the guest with an
    identical SHA-256.
  - A file under a shared folder is offered by its path, which is the same on both sides (R9.1).
    Any other file is copied into `~/Downloads/clipboard/` in the guest.
  - The same holds in reverse.
- **R7.4** No clipboard loops, and no clipboard echo.
  - Check [auto]: a copy on one side produces exactly one change on the other: the Mac's
    `NSPasteboard.changeCount` rises by one, and the guest sees one data-control selection event.

### R8. Disk

Platform facts, from the SDK:
- `VZDiskImageStorageDeviceAttachment` takes a caching mode (`VZDiskImageCachingMode`: automatic,
  uncached, cached) and a synchronization mode (`VZDiskImageSynchronizationMode`):
  - full: "No synchronized data is lost on panic or loss of power";
  - fsync: "the same guarantees as the fsync() system call", which on macOS does not flush the
    drive's cache;
  - none.
- The device is `VZVirtioBlockDeviceConfiguration`, or `VZNVMExpressControllerDeviceConfiguration`
  (NVMe 1.1b, generic platform only).
- The image is raw, or ASIF. ASIF images are created by DiskImageKit or by
  `diskutil image create blank --format ASIF`, which the probe accepted.
- There is no API for block size (except an ASIF image's 512 or 4,096 bytes), discard, or the
  rotational flag.

Facts from the guest today: the virtio disk advertises discard (`discard_max_bytes` 200 GiB,
granularity 512), reports itself rotational, and uses mq-deadline. The baselines, from Appendix D:

| Measurement           | Mac       | Guest disk today | Share today |
|-----------------------|-----------|------------------|-------------|
| Sequential write      | 2,547 MiB/s | 451            | 187         |
| Sequential read       | 4,197 MiB/s | 1,161          | 832         |
| Random 4k read        | 27,300 IOPS | 3,542          | 18,700      |
| 4k writes, fsync each | 324/s       | 126/s          | 1,159/s     |

**Default, decided:**
- Synchronization: full, because durability is not traded away.
- Caching mode and device: whichever of {automatic, uncached, cached} × {virtio-blk, NVMe} measures
  best in C7's fio matrix, at equal durability. Caching mode "cached" counts against the Mac's memory
  twice, once in the guest's page cache and once in the host's, so it wins only by at least 20%.

- **R8.1** The guest's own disk is within a stated factor of the Mac.
  - Check [auto], fio in the scratch guest with 1 GiB files and direct I/O, against the same fio job
    on the Mac:
    - sequential write at least 50% of the Mac (1,270 MiB/s against today's 451);
    - sequential read at least 50% (2,100 MiB/s against 1,161);
    - random 4k read at least 25% (6,800 IOPS against 3,542);
    - 4k writes with fsync each at least 50% of the Mac's rate with `F_FULLFSYNC` (measured by a
      small loop on the Mac, because fio's fsync on macOS does not issue `F_FULLFSYNC`).
  - If no combination of options reaches a factor, C7 reports the best measured figures, and the
    owner sets the factor.
- **R8.2** A guest flush is durable on the Mac.
  - Check [owner, needs sudo on the Mac]: while the guest does 1,000 fsynced 4k writes,
    `sudo fs_usage -f filesys` shows at least 1,000 `F_FULLFSYNC` (or `fsync` with full mode's
    semantics) calls from the Virtualization process on the image file.
- **R8.3** The image file shrinks when the guest deletes data.
  - Check [auto]: write a 4 GiB file in the guest, `sync`, and note `du -k` of the image on the
    Mac. Delete the file and run `fstrim -v /`. Within 60 s `du -k` falls by at least 3.5 GiB.
  - **To verify** whether VZ punches holes for raw images, ASIF images, or neither. If neither, a
    custom virtio-blk device (device ID 2) that implements discard with `fcntl(F_PUNCHHOLE)`
    replaces the stock device, and R8.1 and R8.2 are checked again on it.
- **R8.4** The guest treats the disk as an SSD.
  - Check [auto]: `lsblk -d -o NAME,ROTA,SCHED` shows `ROTA 0` and scheduler `none`. A udev rule in
    the guest module sets this, because VZ exposes no rotational flag.
- **R8.5** The image grows to the configured size at start, never shrinking the logical size. This
  replaces belmont's `truncate`.
  - Check [auto]: after start, `stat -f %z` of the image is at least `disk_size`.

### R9. Shared folders

Platform facts:
- `VZVirtioFileSystemDevice.share` is writable on the running device (macOS 12.0).
- `VZMultipleDirectoryShare` maps names to host directories, each with its own read-only flag.
- So one device with tag `shares` serves every shared folder, and the set changes live.
- The share property rejects `VZLinuxRosettaDirectoryShare`, so Rosetta keeps its own device.
- The device exposes no tuning options.

- **R9.1** A shared folder appears in the guest at the same absolute path as on the Mac, so paths
  copied between the two are valid on both sides.
  - Check [auto]: with `[[share]] path = "/Users/dyl/Downloads"`, `findmnt /Users/dyl/Downloads` in
    the guest shows the share.
  - The agent mounts the tag once at `/run/hypervisor/shares` and bind-mounts each name to its path.
- **R9.2** Adding and removing a shared folder is live.
  - Check [auto]: add a `[[share]]` and run `hypervisor apply`. Within 5 s `ls <path>` in the guest
    lists the Mac directory's files, and the boot ID is unchanged.
  - Removing a share unmounts the path in the guest.
- **R9.3** Read-only shares are read-only.
  - Check [auto]: `touch` in a share with `read_only = true` fails with EROFS or EACCES.
- **R9.4** What fsync on a share does is known and stated in the guest module's documentation.
  - Today's figure (1,159 fsyncs/s, faster than the Mac's own 324/s) suggests that the sync does not
    reach the Mac's disk.
  - Check [owner, sudo]: `fs_usage` during 1,000 fsyncs on a share counts the syncs that reach the
    file. The result is written into the module's documentation.
- **R9.5** Small-file speed on a share is measured, not promised.
  - Check [auto]: the harness reports the 20,000-file create and delete times, `rg`, and
    `git status`, for the guest disk and for a share, with today's figures as the baseline.
  - If open decision 2 is (a), there is no target, because working trees are on the guest disk.

### R10. Live reconfiguration and machine state

The owner's question: change the running guest when the configuration changes, without ending its
sessions. The table states, for each property, what VZ allows while the guest runs. Evidence is from
the macOS 27.0 headers, and from the probes in Appendix B where marked.

| Property | Live? | Evidence |
|---|---|---|
| Memory limit | Live, up to the ceiling | `VZVirtioTraditionalMemoryBalloonDevice.targetVirtualMachineMemorySize` is readwrite (11.0); set on a running guest in the probe. |
| Memory ceiling | Never changes: derived as the Mac's maximum at every start | `memorySize` exists only on `VZVirtualMachineConfiguration`. No hot-add API. A custom virtio-mem device validates, but Linux's virtio-mem needs a guest-physical region the custom device API does not expose (only one shared memory region behind a PCI BAR whose address the host is not told). |
| CPU count | Never changes: derived | `CPUCount` exists only on the configuration. |
| Shared folders | Live (set, add, remove, read-only per folder) | `VZVirtioFileSystemDevice.share` readwrite (12.0) with `VZMultipleDirectoryShare`. |
| Number of virtiofs devices, Rosetta | At next start | `directorySharingDevices` exists only on the configuration. Setting a Rosetta share on a running device raises an exception. |
| Root disk path, disk size | At next start | `storageDevices` exists only on the configuration. Attachments are immutable, with no capacity-change API. |
| Extra disks | Live, as USB mass storage | `VZUSBMassStorageDevice` is "hot-pluggable" via `-[VZUSBController attachDevice:completionHandler:]` (15.0). |
| Discard | Always on, not configurable | The device advertises it (measured in the guest). No API. |
| Network attachment | Live | `VZNetworkDevice.attachment` readwrite (12.0). Not exposed in the configuration, because NAT is always used. |
| MAC address | At next start | `MACAddress` exists only on `VZNetworkDeviceConfiguration`. |
| Port forwards (Unix and LAN) | Live | Host-side listeners over vsock: `-[VZVirtioSocketDevice connectToPort:completionHandler:]`. |
| USB devices | Live | `attachDevice:` / `detachDevice:` (15.0). `VZUSBPassthroughDeviceConfiguration` (27.0) needs `com.apple.developer.accessory-access.usb`. |
| Sound streams | At next start | `audioDevices` exists only on the configuration. `VZVirtualMachine` has no runtime sound property. |
| Display resolution | Live | `-[VZGraphicsDisplay reconfigureWithSizeInPixels:error:]` (14.0). `VZVirtualMachineView.automaticallyReconfiguresDisplay`. |
| Display scale | Live, set in the guest | Not a device property. The agent sets niri's output scale from the Mac screen's `backingScaleFactor`. |
| Number of displays | At next start on the stock device. Live on the custom GPU (C13) | `graphicsDevices` exists only on the configuration. A custom virtio-gpu enables scanouts by itself. |
| Clipboard, notifications, time, battery, camera | Live | Agent features over vsock. |
| Nested virtualization | At next start | A `VZGenericPlatformConfiguration` property. |

**The whole machine state.**
- `-[VZVirtualMachine saveMachineStateToURL:completionHandler:]` and `restoreMachineStateFromURL:`
  (14.0) work for Linux guests on this Mac:
  - The probe saved a running Linux guest in 2.78 s (a 60 MiB file for a small guest).
  - A new process restored it in 1.75 s and resumed it, and the guest's console continued where it
    stopped.
- `validateSaveRestoreSupportWithError:` accepts every stock device this specification uses, and
  accepts custom devices that set `supportsSaveRestore` and implement the delegate's save and
  restore methods.
- **A restore into a different hardware configuration is refused.** Restoring with `memorySize`
  768 MiB a state saved at 512 MiB failed with "invalid argument". A change marked "at next start"
  therefore cannot be applied by a pause and restore. It needs a guest reboot.
- **Upgrading the hypervisor without rebooting the guest is possible**: stop saves the state, and the
  new binary restores it. Host-side connections (ssh over vsock, agent) reset and reconnect. Guest
  processes, windows and the boot ID survive.

The requirements:

- **R10.1** One reconciliation path. `plan(running: Option<&Machine>, desired: &Config) -> Plan`
  classifies every property as `Live`, `NextStart` or `Refused(reason)`.
  - `run` is `plan(None, …)`, which applies everything.
  - `plan` prints the plan; `apply` prints it and applies the live items.
  - Check [auto]: unit tests cover every row of the table; they run on Linux.
- **R10.2** `hypervisor apply <cfg>` tells the running hypervisor, through the control socket, to
  re-read the configuration file. It answers per property, in a fixed text format of one line per
  changed property: `<property> <old> -> <new> live|next start|refused: <reason>`. It exits 0 when
  nothing was refused.
  - The running hypervisor re-reads its own file, so the file always describes what the next start
  will run.
  - Not a signal, because a signal cannot answer. Not file watching, because nobody would read the
    answer.
  - Check [auto]: an `apply` changing memory, adding a share and changing `displays` prints exactly
    three lines with `live`, `live`, `next start`.
- **R10.3** The live checks of R3.2 and R9.2 pass with the guest's sessions intact.
  - Check [auto]: the boot ID is unchanged; a `tmux` session started before the change still exists;
    and the agent's connection count rose by zero.
- **R10.4** Stopping saves the state when it can be restored, and otherwise shuts down cleanly.
  - On SIGTERM (launchd stop, Mac logout or shutdown), the hypervisor pauses the guest and saves
    `<state>/machine.vzsave` with a record of the hardware it ran.
  - It shuts the guest down cleanly instead (`requestStopWithError:`, then up to 90 s) when the
    hardware part of the configuration file differs from the running one, because that state could
    not be restored.
  - Check [auto]: both branches, on the scratch guest.
- **R10.5** Starting restores saved state only when it is valid, and uses it once.
  - It restores only if the saved hardware record equals the configuration's hardware, and the disk
    image's inode, size and modification time equal those recorded at save. Otherwise it boots and
    deletes the save.
  - After a successful restore the save file is deleted, because it holds all of the guest's memory,
    including secrets, and a second restore over a newer disk would corrupt it.
  - After a restore the agent steps the guest clock (R12.1).
  - Check [auto]: restore; touch the disk while stopped, then start, which boots fresh; start twice
    after one save, where the second start boots.
- **R10.6** The hypervisor upgrades without rebooting the guest.
  - Check [auto]: start `sleep infinity` in the scratch guest and record its PID and the boot ID.
    Install a build with a new version and run `launchctl kickstart -k gui/<uid>/local.hypervisor.<name>`.
    Within 15 s the agent reconnects with the same boot ID, the PID is alive, and the reported
    hypervisor version is the new one.
- **R10.7** The guest's session survives a Mac reboot.
  - Check [owner]: with Firefox and a terminal open in the guest, restart the Mac and log in. The
    same windows are there.

### R11. Networking

- **R11.1** Outbound network and DNS from the guest through VZ's NAT.
  - Check [auto]: `curl -sI https://cache.nixos.org` succeeds.
  - The MAC address is the configured one, so a guest IP derived from DHCP is stable.
- **R11.2** Ports of the guest are reachable from the LAN.
  - A `[[forward]]` with a TCP `listen` address makes the hypervisor listen on the Mac and carry each
    connection to the guest port over vsock. The guest service listens on vsock: systemd socket units
    accept `ListenStream=vsock::<port>`. No vmnet, no bridging entitlement.
  - Check [auto]: `python3 -m http.server --bind` on a vsock-activated socket in the guest is
    reached by `curl http://<Mac LAN address>:8080/` from the Mac.
  - Check [owner]: the same from a phone on the same network.
  - **To verify** whether macOS's application firewall asks for permission on the first listen. If
    it does, that is one more permission under R2.2.
- **R11.3** Adding or removing a forward is live.
  - Check [auto]: an `apply` with a new `[[forward]]` makes the socket appear, and the guest port is
    reachable through it within 2 s.

### R12. Time, sleep, power and notifications

- **R12.1** The guest's clock is right after Mac sleep, after a restore, and after a resume.
  - The hypervisor sends its wall clock to the agent on every discontinuity: wake
    (`NSWorkspaceDidWakeNotification`), resume, restore. The agent steps the clock
    (`clock_settime`), and NTP continues from there.
  - Check [auto]: pause the scratch guest for 120 s and resume it; within 5 s the guest's `date
    +%s.%N` is within 100 ms of the Mac's.
  - Check [owner]: close the lid for five minutes, open it, and `date` in the guest is right.
- **R12.2** The guest sees the Mac's battery and power source.
  - The agent writes the `test_power` module's runtime parameters (`battery_capacity`,
    `battery_status`, `ac_online`), so UPower and status bars see a battery. The module is
    `CONFIG_TEST_POWER=m` in the guest kernel today.
  - Check [auto]: `cat /sys/class/power_supply/test_battery/capacity` equals the percentage from
    `pmset -g batt` ±1 within 60 s of a change, and `ac_online` follows unplugging.
- **R12.3** The Mac does not idle-sleep while the guest is busy.
  - While the guest's load average exceeds 1, or the agent reports an inhibitor (systemd
    `sleep`/`idle` inhibitors), the hypervisor holds an `IOPMAssertion` of type
    `PreventUserIdleSystemSleep`.
  - Check [auto]: during a `stress-ng --cpu 4` run, `pmset -g assertions` lists the assertion with
    the hypervisor's name, and it is gone within 60 s after.
- **R12.4** Guest notifications appear as Mac notifications.
  - The agent is the guest's `org.freedesktop.Notifications` server, and the hypervisor posts each
    notification with `UNUserNotificationCenter`.
  - Check [owner]: `notify-send hello` in the guest shows a Mac banner. Clicking it brings the
    hypervisor's window forward.

### R13. CPU

Platform fact: the configuration has only `CPUCount`. VZ exposes no topology, affinity or QoS for
virtual CPUs, so performance and efficiency cores are scheduled by macOS, and the guest sees 11
identical CPUs. Today's measurement already puts single-thread work within about 10% of native.

- **R13.1** The guest has every core of the Mac.
  - Check [auto]: `nproc` in the guest equals `sysctl -n hw.ncpu` on the Mac.
- **R13.2** Single-thread speed within 15% of the Mac.
  - Check [auto]: SHA-256 of 2 GiB takes at most 1.15 times the Mac's time (today 0.74 s against
    0.67 s).
- **R13.3** All-core throughput within 15% of the Mac.
  - Check [auto]: `openssl speed -multi <ncpu> sha256` in the guest reaches at least 85% of the same
    command on the Mac.
  - If it falls short because efficiency cores run virtual CPUs, that is reported. Nothing in the API
    can change it.

### R14. Rosetta and nested virtualization

- **R14.1** x86-64 Linux binaries run through Rosetta. `VZLinuxRosettaAvailability` reads
  "installed" on this Mac; the guest's page size is 4 KiB.
  - Check [auto]: `nix run nixpkgs#legacyPackages.x86_64-linux.hello` in the guest prints
    `Hello, world!`.
  - The guest module enables `virtualisation.rosetta`, using `VZLinuxRosettaUnixSocketCachingOptions`
    for ahead-of-time caching.
- **R14.2** KVM works inside the guest. `isNestedVirtualizationSupported` is true on this Mac, so
  NixOS VM tests run in `dev`.
  - Check [auto]: `/dev/kvm` exists in the guest, and a minimal `nixosTest` passes with KVM
    acceleration in its log.

### R15. Camera

VZ has no camera device. The hypervisor captures with AVFoundation (camera permission under R2.2).
It sends frames over vsock to the agent, which writes them to a `v4l2loopback` device.

- **R15.1** The Mac's camera is a video device in the guest.
  - Check [auto]: `ffmpeg -f v4l2 -i /dev/video0 -frames:v 1 x.jpg` produces a 1280×720 image.
  - Check [owner]: it shows the owner, and the Mac's camera light is on only while a guest process
    reads the device.

### R16. USB

- **R16.1** A disk image attaches as a USB mass storage device while the guest runs.
  - Check [auto]: `[[usb]] image = "…"` with `apply` makes `lsblk` show it within 5 s; removing it
    detaches it.
- **R16.2** USB passthrough of a physical device. This applies only if open decision 1 is (b).
  - Check [owner]: a USB serial adapter listed by vendor and product ID appears in `lsusb` in the
    guest, and detaching it in the configuration returns it to macOS.

### R17. Disk snapshots

- **R17.1** `hypervisor snapshot <cfg> <label>` pauses the guest, clones the disk image with
  `clonefile` (APFS copy-on-write) to `<state>/snapshots/<label>.<ext>`, and resumes.
  - Check [auto]: the guest is paused for under 1 s regardless of disk size, and the snapshot uses
    no new space until either copy changes (`du`).
  - Booting a scratch configuration whose `disk` is the snapshot shows the file system as it was.
- A snapshot is crash-consistent: what was not yet flushed in the guest is not in it. Restoring one
  means pointing `disk` at it, which is an at-next-start change.

### Ranked last or excluded, with the reason

- **Guest windows as separate Mac windows**: excluded. It puts two window managers over one desktop,
  and niri is the one the owner chose.
- **Per-agent micro-VMs, a unikernel platform**: excluded by the owner.
- **Pinning virtual CPUs to performance cores**: the platform does not allow it. The configuration
  has only `CPUCount`.
- **Memory hot-add beyond the ceiling**: unnecessary, because the ceiling is already the Mac's
  maximum. A custom virtio-mem device would need a guest kernel change (R10 table).
- **A custom virtiofs device** (FUSE over virtio with a DAX window) **to speed up shares**: deferred.
  If open decision 2 is (a), it is not needed. Revisit only if R9.5's figures matter after that.
- **EFI Secure Boot** (new in macOS 27: `-[VZEFIVariableStore enableSecureBootWithPlatformKey:error:]`):
  excluded. It adds key management to protect a disk only the owner's account can reach, and the
  guest boots by systemd-boot without signatures today.
- **Touch ID for `sudo` in the guest**: ranked last. It is a new security-sensitive path, from the
  Mac's LocalAuthentication through the agent to PAM, and adds no capability.
- **Bluetooth devices directly in the guest**: there is no VZ API. Bluetooth audio works through the
  Mac's default sound devices (R6).
- **SPICE clipboard agent**: not used. See "Decisions made".
- **Bridged networking**: excluded. It needs the restricted `com.apple.vm.networking` entitlement,
  and R11.2 reaches the same result.

## Architecture

### Processes

```
Mac (owner's login session)                          Guest (NixOS)
┌────────────────────────────────────────┐            ┌─────────────────────────────┐
│ launchd agent local.hypervisor.<name>  │            │ systemd                     │
│  Hypervisor.app/Contents/MacOS/        │            │  hypervisor-agent.service   │
│   hypervisor run <cfg>                 │  vsock     │   (clipboard, memory, time, │
│    ├ VZVirtualMachine (XPC service     │◄──────────►│    power, notifications,    │
│    │   com.apple.Virtualization.*)     │ port 1024  │    shares, camera, freeze)  │
│    ├ custom virtio devices (in proc)   │            │  sshd on vsock:22           │
│    ├ windows, input, pasteboard        │ port 22 …  │  niri                       │
│    ├ balloon controller                │            │                             │
│    ├ control.sock  forward/<port>.sock │            │                             │
│    └ TCP listeners for LAN forwards    │            │                             │
└────────────────────────────────────────┘            └─────────────────────────────┘
```

VZ runs the guest's CPUs and memory in its own XPC service process. Custom virtio device delegates
run in the hypervisor's process (`VZCustomVirtioDeviceDelegateProvider`: "The delegate runs in the
same process as the guest's `VZVirtualMachine` instance").

### Modules (Rust workspace)

Each module has a small interface. Only `vz` and `app` touch macOS APIs. Everything else builds and
is tested on Linux.

| Crate | Interface | Depends on |
|---|---|---|
| `config` | `Config::parse(&str) -> Result<Config>`; `Config::hardware(&self) -> Hardware` (the part a saved state depends on, `Eq + Serialize`) | serde, toml |
| `plan` | `plan(running: Option<&Running>, desired: &Config) -> Plan`; `Plan: Display` (the fixed text format of R10.2) | config |
| `protocol` | `enum ToGuest`, `enum ToHost`: the agent messages, JSON lines over a byte stream | serde |
| `memory` | `fn target(host: HostMemory, guest: GuestMemory, limit: u64) -> u64`, a pure function evaluated every 2 s | |
| `devices` | Each custom virtio device as a state machine over a `trait Queue { fn next(&mut self) -> Option<Chain>; … }`: `input` (keyboard, touchpad), later `gpu` and, if needed, `blk` | protocol-free; virtio-bindings |
| `vz` | `Machine::start(&Config, Restore) -> Machine`; `Machine::apply(&Plan)`; `Machine::save(&Path)`; `Machine::stop()`; the macOS 27 bindings not yet in objc2-virtualization | objc2, objc2-virtualization, block2, config, devices |
| `app` (binary `hypervisor`) | The commands `run`, `plan`, `apply`, `console`, `snapshot`; the control socket; windows and input; pasteboard; vsock forwards; launchd signals | vz, plan, memory, protocol, objc2-app-kit, objc2-av-foundation |
| `agent` (binary, Linux) | The guest side of `protocol` | protocol, wayland-client (data-control), zbus |
| `harness` (binary `hypervisor-test`) | `hypervisor-test run [CHECK…]` (section "Test harness") | config |

### Configuration

One TOML file per guest. Keys that are absent take the default shown. The "Applies" column is R10's
answer.

```toml
name = "dev"                    # required. VZ label, launchd label suffix, state directory name.
                                # Applies: refused (a different name is a different machine).
disk = "/path/to/disk.raw"      # required. Root disk image, raw or ASIF. Applies: at next start.
disk_size = "200GiB"            # optional. The image is grown to at least this at start, never
                                # shrunk. Applies: at next start.
memory = "16GiB"                # optional, default: the Mac's maximum minus 2 GiB. The most the
                                # guest may hold; the ceiling is always the Mac's maximum.
                                # Applies: live. Refused above the ceiling.
mac_address = "02:…"            # optional, default derived from name. Applies: at next start.
displays = 1                    # 0 to 16. 0 runs without a window. Applies: at next start (live from C13).
sound = { output = true, input = true }   # Applies: at next start.
rosetta = true                  # Applies: at next start.
nested_virtualization = false   # Applies: at next start.
camera = false                  # Applies: live.

[[share]]                       # zero or more. Mounted at the same path in the guest.
path = "/Users/dyl/Downloads"   # absolute, an existing directory on the Mac.
read_only = false               # Applies: live (adding, removing and this flag).
# tag = "…"                     # C1 to C7 only: one virtiofs device per share with this tag, for
                                # parity with the existing guest. Removed in C8.

[[forward]]                     # zero or more. Applies: live.
guest = 22                      # guest vsock port.
listen = "unix"                 # "unix": <state>/forward/<guest>.sock. Or "<address>:<port>": TCP on the Mac.

[[usb]]                         # zero or more. Applies: live.
image = "/path/to/extra.img"    # a disk image as USB mass storage, or:
# vendor = 0x0403               # passthrough of a physical device by vendor and product ID
# product = 0x6001              # (only with open decision 1 (b)).
read_only = false
```

There are no keys for CPU count, memory ceiling, state directory, EFI variables, machine identifier,
console, vsock, the balloon, the clipboard or keyboard behaviour. These are derived or always on.

### The guest side

The flake exports `nixosModules.guest`. It:
- loads `virtio_snd`, `virtio_gpu`, `virtio_input`, `vmw_vsock_virtio_transport`, `test_power`
  and `v4l2loopback` (the last when `camera` is used);
- runs `hypervisor-agent` as a system service, plus a user service for the Wayland clipboard and
  notifications;
- adds the udev rule of R8.4;
- enables Rosetta per R14.1, and the `fstrim` timer;
- mounts the `shares` tag (from C8).

The agent is the only guest-side process this repository ships. It never opens a network port, and
it talks only to vsock CID 2, port 1024.

### The channel

virtio-vsock (`VZVirtioSocketDeviceConfiguration`). Uses:
- The agent connects to the host on port 1024. The hypervisor listens with
  `-[VZVirtioSocketDevice setSocketListener:forPort:]`.
- `[[forward]]` connections go from the host to the guest with `connectToPort:completionHandler:`.

Messages are newline-delimited JSON, one `protocol` enum value per line, so the owner can watch the
traffic with `socat`. Bulk data (clipboard images and files, camera frames) goes on a separate vsock
connection per transfer, announced by a JSON message, so the control line never stalls behind a
large payload.

### Signing and packaging

- `nix build .#hypervisor` (aarch64-darwin, against `apple-sdk_27`) produces an unsigned
  `Hypervisor.app`. The build is pure; the signing key never enters the Nix store.
- `nix run .#install -- --key <file> --cert <file>` copies the bundle to
  `~/Applications/Hypervisor.app` and signs it there with `rcodesign` (nixpkgs `rcodesign`, verified
  on the Mac). It uses the bundle identifier `local.hypervisor`, the entitlements of R2.3, and an
  Info.plist that carries `NSMicrophoneUsageDescription`, `NSCameraUsageDescription` and the version.
  It then writes and loads the launchd agent.
- The owner holds the key. Whether belmont derives it from its seed is belmont's business; the
  hypervisor takes a file path.

### Implementation language, how it is built and reviewed

- Rust, for the reasons under "Decisions made".
- Agents build the Linux crates and run their unit tests on `dev`. They build the macOS binary
  on the Mac through Nix, the only toolchain that links against the 27.0 SDK there.
- The owner reviews Rust. The unsafe code is confined to `vz` and `devices`: guest memory access,
  and the Objective-C calls objc2 marks unsafe. The workspace sets `unsafe_code = "deny"`, and each
  allowed site carries `#[expect(unsafe_code, reason = "…")]`, so the review list is
  `rg 'expect\(unsafe_code'`.

## Checkpoints

Each checkpoint is sized for one agent session. It ends with the harness output of its checks pasted
into its report, and leaves the owner something usable. Requirements not listed under a checkpoint
are left for later checkpoints.

**C1. Parity, harness and identity.** Run the existing `dev` disk exactly as vfkit does, so the owner
can switch and switch back.
- Adds:
  - the workspace and flake;
  - `config` (the parity keys, including `[[share]] tag`);
  - `hypervisor run`, which boots by EFI with persistent EFI variables and machine identifier, and
    configures virtio-blk on the raw image, NAT with the configured MAC, a virtio console to
    `<state>/console.log`, virtio-rng, one virtiofs device per share with its tag, and vsock with
    `[[forward]] listen = "unix"`;
  - SIGTERM, which requests a guest stop and waits up to 90 s;
  - `hypervisor console`;
  - the signing and install path;
  - the test harness, and the scratch guest image (`packages.aarch64-linux.test-guest`).
- Checks:
  - R2.1, R2.3, R1.1, R1.2, R1.3, R11.1, R13.1, R13.2, R13.3.
  - [auto] `lspci -n` in the scratch guest lists the same virtio device IDs as `dev` today (1041,
    1042, 1043, 1044, 105a), plus 1053 for vsock.
  - [auto] SIGTERM produces a clean guest shutdown (`journalctl -b -1` ends with `Reached target
    System Power Off`).
  - [owner] `dev` boots under the hypervisor with vfkit stopped; its six virtiofs mounts are present;
    it boots under vfkit again afterwards.
- Leaves: display, sound, memory beyond a fixed size, live changes, saved state, the agent.

**C2. Memory, the agent and live reconfiguration.**
- Adds:
  - the ceiling derived as the Mac's maximum;
  - the traditional balloon, with the `memory` controller;
  - the guest module and the agent (hello, memory reports);
  - `plan`, `apply` and the control socket, with the full R10 table implemented as `Plan`, applying
    the live rows that exist so far (memory and forwards);
  - experiment E-mem.
- Checks: R3.1 to R3.4, R10.1, R10.2 (with shares reported "next start" until C8), R10.3, R11.3,
  R3.5 [owner].
- Leaves: free page reporting (unless E-mem succeeds, in which case it becomes C2b), saved state.

**C3. Saved state.**
- Adds: save on stop and restore on start under R10.4 and R10.5, and the clock step after a
  restore.
- Checks: R10.4, R10.5, R10.6, R12.1 (pause and resume part), R1.6, R10.7 [owner].
- Leaves: custom devices (each must later implement save and restore to keep these checks passing).

**C4. Display and keyboard (stock devices).** The owner gets his graphical session.
- Adds: one VZ virtio-gpu device per display, `VZVirtualMachineView` in a window per display, full
  screen, `automaticallyReconfiguresDisplay`, the USB keyboard and absolute pointer,
  `capturesSystemKeys`, the reserved chord, and the scale setting through the agent.
- Checks: R4.1, R4.2, R5.1, R5.2, R5.3, R1.3 with the display up, and the saved-state checks of C3
  with a display.
- Leaves: gestures, refresh rate, live displays, the GPU.

**C5. Sound.** This is the first permission prompt, and so the first real test of the identity.
- Adds: the virtio-snd device with the Mac's default input and output.
- Checks: R6.1 to R6.5, R2.2 (microphone).
- Leaves: nothing in this area.

**C6. Clipboard.**
- Adds: the pasteboard watcher (polling `changeCount`), Wayland data-control in the agent, and
  bulk transfers.
- Checks: R7.1 to R7.4, R2.2 (pasteboard, if asked).
- Leaves: nothing in this area.

**C7. Disk.**
- Adds: the fio matrix and the chosen defaults, discard (and the custom virtio-blk if R8.3 needs
  it), the SSD udev rule, `disk_size`, and ASIF support.
- Checks: R8.1 to R8.5.
- Leaves: snapshots.

**C8. Shared folders.**
- Adds: one virtiofs device with `VZMultipleDirectoryShare`, mounts at the same path, live changes,
  and removal of `tag`. This needs the owner's guest configuration to switch from per-tag mounts to
  the guest module's mounts.
- Checks: R9.1 to R9.5, R2.2 (folders).
- Leaves: a custom virtiofs device.

**C9. Time, power and notifications.**
- Adds: the wake clock step, battery, the idle-sleep assertion, and notifications.
- Checks: R12.1 to R12.4, R2.2 (notifications).

**C10. LAN forwards.**
- Adds: TCP `listen` for `[[forward]]`.
- Checks: R11.2, R11.3.

**C11. Rosetta and nested virtualization.**
- Checks: R14.1, R14.2.

**C12. Touchpad and keyboard as custom virtio-input devices.**
- Adds: custom virtio-input devices, a keyboard and a multitouch touchpad fed from `NSTouch`, which
  replace the USB keyboard and pointer, with save and restore support.
- Checks: R5.1, R5.4, and C3's checks again.

**C13. Custom virtio-gpu, 2D.**
- Adds: the custom virtio-gpu device (2D resources, EDID with the physical size, scanouts enabled
  live), a Metal-layer window presenting at the display's refresh rate, save and restore of 2D
  state, and live `displays`. The stock graphics device and `VZVirtualMachineView` are deleted.
- Checks: R4.1 to R4.4, R10.2 for `displays` now live, and C3's checks again.

**C14. Venus.**
- Adds: rutabaga_gfx with virglrenderer built for darwin with Venus, on KosmicKrisp (MoltenVK as
  fallback), packaged in the flake, and blob resources through the device's shared memory region.
- Checks: R4.5.
- Leaves, and reports: whether live Venus contexts survive save and restore. If they do not, the
  checkpoint states which guest processes lose their GPU context at a save, and the owner decides
  between saving with that loss and shutting down.

**C15. Camera.** Checks: R15.1, R2.2 (camera).

**C16. USB.** Checks: R16.1, and R16.2 if open decision 1 is (b).

**C17. Snapshots.** Checks: R17.1.

At C14, full throughput is reached. Every requirement above has a passing check, or a reported
measurement that the owner has accepted.

## How the work is steered

### Rules for an implementing agent

1. **Done means the checks' real output.** A checkpoint is done when `hypervisor-test run <its
   checks>` has been run on the Mac and its full output is pasted into the report, unedited, with
   every check passing or marked [owner] and waiting. A claim without output is not done.
2. **Trials run on scratch guests only.**
   - Never start, stop, reconfigure or read the disk of the owner's `dev`, and never touch
     `/var/lib/belmont`.
   - The harness creates everything under `$TMPDIR/hypervisor-test/<run>/` and deletes it after a
     passing run.
3. **Memory on the Mac is scarce.** The harness refuses to start a scratch guest when
   `memory_pressure` reports less than 25% free. Scratch guests get 2 GiB unless a check needs more,
   and the check says so.
4. **The owner's hands are asked for, never assumed.** These need the owner:
   - granting a permission;
   - listening, looking, speaking;
   - closing the lid;
   - `sudo` on the Mac;
   - switching `dev` itself.

   The harness prints what to do and records the owner's answer with the check. An agent never
   changes System Settings.
5. **A failed check is reported, not worked around.**
   - The report gives the check ID, the command, the expected and the measured value, and the log
     path.
   - It adds one sentence on the cause if known, and whether the requirement or the check might be
     wrong.
   - Changing a threshold or a requirement is the owner's decision.
6. **The SDK is the ground truth.** An API is used only after it has been read in the macOS 27.0
   SDK headers (`apple-sdk_27` in nixpkgs). Anything unclear is settled by a probe before it is
   designed around, and the probe is added to the harness as a check.
7. **Builds.** The Linux crates are built and tested on `dev`. The macOS binary is built on the Mac
   through Nix only. Agents reach the Mac with `belmont exec laptop -- …`.
8. **Commits.** Conventional commits, no attribution trailers, one checkpoint per branch.

### Test harness (built in C1)

`hypervisor-test` runs on the Mac.

- `hypervisor-test run [CHECK…]` does the following:
  1. builds (or reuses) the scratch guest image;
  2. clones it into a fresh run directory;
  3. writes a configuration;
  4. starts `hypervisor run` as a child process (not under launchd, except for the checks that test
     launchd);
  5. waits for ssh over the forwarded vsock socket;
  6. runs each named check, or all checks of the current and earlier checkpoints.
- Each check is a script `checks/<ID>.sh`, for example `checks/R3.2.sh`, with a header:

  ```sh
  # requirement: R3.2
  # needs: auto | owner
  # threshold: free total within 1% of 16GiB within 5 s
  ```

  The script gets `$GUEST` (an ssh command into the scratch guest), `$HV` (the `hypervisor` binary)
  and `$CFG`. It prints one line `measured: <value>` and exits 0 on pass.
- Output: a table with columns check, result (pass, fail, owner-pass, owner-fail, skipped), measured,
  threshold and log path. The same data goes to `results.json` in the run directory.
- `[owner]` checks print their instructions and wait for `y`, `n` or a note. With `--unattended` they
  are skipped and listed as waiting.
- Baselines come from `hypervisor-test baseline`, which runs the same workloads on the Mac itself
  and, where a check compares against vfkit, under vfkit with the same scratch image.

## Appendix A. SDK evidence

Source: the macOS 27.0 SDK, `/nix/store/…-macOS-SDK-27.0` (nixpkgs `apple-sdk_27`; Virtualization
framework version 308.1.7). The Mac's Command Line Tools have only SDK 26.2.

### New in macOS 27.0 (`API_AVAILABLE(macos(27.0))`)

- Custom virtio devices:
  - `VZCustomVirtioDeviceConfiguration`: `deviceID`, `PCIClassID`, `PCISubclassID`,
    `virtioQueueCount`, `mandatoryFeatures`, `optionalFeatures`, `deviceSpecificConfiguration`,
    `provider`, `sharedMemoryRegions`, `+maximumAllowedSharedMemoryRegionCount` (1 on this Mac),
    `supportsSaveRestore`.
  - `VZCustomVirtioDevice`: `delegate`, `deviceQueue`, `negotiatedFeatures`, `sharedMemoryRegions`,
    `-guestMemoryMappingAtPhysicalAddress:length:`, `-queueAtIndex:`, `-requestDeviceReset`,
    `-updateDeviceSpecificConfiguration:completionHandler:`.
  - `VZCustomVirtioDeviceDelegate`: `didReceiveNotificationForQueue:`, `DidAcceptDriverOk:`,
    `WillStop:`, `WillPause:`, `WillResume:`, `WillReset:`, `SaveStateForRestore:` and
    `ShouldRestore:saveState:`.
  - The provider classes: `VZCustomVirtioDeviceConfigurationDelegate`, `VZCustomVirtioDeviceProvider`
    and `VZCustomVirtioDeviceDelegateProvider` ("The delegate runs in the same process as the
    guest's `VZVirtualMachine` instance").
  - Queues: `VZVirtioQueue` (`nextElement`, `queueIndex`, `queueSize`) and `VZVirtioQueueElement`
    (read and write buffers, `returnToQueue`).
  - Memory: `VZGuestMemoryMapping` (`mutableBytes`, `physicalAddress`, `length`) and
    `VZVirtioSharedMemoryRegion(Configuration)` (`mapMemory:atOffset:size:completionHandler:`,
    `unmapMemoryAtOffset:size:completionHandler:`).
  - Feature bits and device configuration: `VZVirtioFeatureSet`, `VZNegotiatedVirtioFeatureSet` and
    `VZVirtioDeviceSpecificConfiguration`.
  - `VZVirtualMachineConfiguration.customVirtioDevices`.
- `VZVirtualMachineConfiguration.label`.
- `VZUSBPassthroughDevice` and `VZUSBPassthroughDeviceConfiguration` (`initWithDevice:(AAUSBAccessory
  *)`); `VZUSBControllerDelegate` (`usbPassthroughDeviceDidDisconnect:`). AccessoryAccess's
  `AAUSBAccessoryManager` documentation: "Sign your application with the
  `com.apple.developer.accessory-access.usb` entitlement."
- EFI Secure Boot on `VZEFIVariableStore`:
  - `enableSecureBootUsingDefaultPlatformKeyWithError:`, `enableSecureBootWithPlatformKey:error:`,
    `disableSecureBootWithError:`, `resetSecureBootWithError:`;
  - `enrollDefaultSecureBootSignaturesWithError:`, `enrollSecureBootSignatures:error:`;
  - `VZEFISignature*` and `VZEFISignatureDatabaseConfiguration`.
- `VZGuestProvisioningOptions` and `VZMacGuestProvisioningOptions` (macOS guests).
- Swift only: `VZDiskImageStorageDeviceAttachment(diskImage: DiskImageKit.DiskImage, …)`, where
  DiskImageKit (macOS 27.0) has ASIF and RAW creation and stackable `overlay` and `cache` layers;
  and `VZVirtualMachineViewAdaptor`.

### Used by this specification, with first availability

| Area | Class or member | macOS |
|---|---|---|
| Machine | `VZVirtualMachine` (start, pause, resume, stop, `requestStopWithError:`), `VZVirtualMachineDelegate` | 11.0 |
| | `-saveMachineStateToURL:`, `-restoreMachineStateFromURL:`, `-validateSaveRestoreSupportWithError:` | 14.0 |
| | `VZVirtualMachine.queue` | 26.0 |
| Platform, boot | `VZGenericPlatformConfiguration` 12.0; `machineIdentifier`, `VZGenericMachineIdentifier` 13.0; `nestedVirtualizationEnabled` 15.0; `VZEFIBootLoader`, `VZEFIVariableStore` 13.0; `VZLinuxBootLoader` 11.0 | |
| Memory | `VZVirtioTraditionalMemoryBalloonDevice(Configuration)`, `targetVirtualMachineMemorySize` | 11.0 |
| Disk | `VZDiskImageStorageDeviceAttachment` 11.0 (caching and synchronization modes 12.0); `VZVirtioBlockDeviceConfiguration` 11.0 (`blockDeviceIdentifier` 12.3); `VZNVMExpressControllerDeviceConfiguration` 14.0; `VZDiskBlockDeviceStorageDeviceAttachment`, `VZNetworkBlockDeviceStorageDeviceAttachment`, `VZDiskSynchronizationMode` 14.0 | |
| USB | `VZXHCIControllerConfiguration`, `VZUSBController` (attach, detach), `VZUSBMassStorageDevice` 15.0; `VZUSBMassStorageDeviceConfiguration` 13.0 | |
| Shares | `VZVirtioFileSystemDeviceConfiguration`, `VZVirtioFileSystemDevice` (`share` readwrite), `VZMultipleDirectoryShare`, `VZSharedDirectory` 12.0; `VZLinuxRosettaDirectoryShare` 13.0, caching options 14.0 | |
| Network | `VZVirtioNetworkDeviceConfiguration`, `VZNATNetworkDeviceAttachment`, `VZFileHandleNetworkDeviceAttachment` 11.0; `VZNetworkDevice.attachment` readwrite 12.0; `VZBridgedNetworkDeviceAttachment` 11.0 (restricted entitlement); `VZVmnetNetworkDeviceAttachment` 26.0 with vmnet's `vmnet_network_create`, `vmnet_network_configuration_add_port_forwarding_rule`, `…_add_dhcp_reservation`, `…_set_mtu` 26.0 | |
| vsock | `VZVirtioSocketDeviceConfiguration`, `VZVirtioSocketDevice` (`connectToPort:`, `setSocketListener:forPort:`) | 11.0 |
| Console | `VZVirtioConsoleDeviceSerialPortConfiguration`, `VZFileSerialPortAttachment`, `VZFileHandleSerialPortAttachment` 11.0; `VZVirtioConsoleDeviceConfiguration`, ports 13.0 | |
| Sound | `VZVirtioSoundDeviceConfiguration`, input and output stream configurations, `VZHostAudioInputStreamSource`, `VZHostAudioOutputStreamSink` | 12.0 |
| Display | `VZVirtioGraphicsDeviceConfiguration`, `VZVirtioGraphicsScanoutConfiguration` (one scanout per device) 13.0; `VZGraphicsDisplay` (`reconfigureWithSizeInPixels:error:`, observers) 14.0; `VZVirtualMachineView` 12.0 (`capturesSystemKeys`; `automaticallyReconfiguresDisplay` 14.0) | |
| Input | `VZUSBKeyboardConfiguration`, `VZUSBScreenCoordinatePointingDeviceConfiguration` 12.0; `VZMacKeyboardConfiguration` 14.0 and `VZMacTrackpadConfiguration` 13.0 (macOS guests only, per their headers) | |
| Clipboard | `VZSpiceAgentPortAttachment` (`sharesClipboard`, `spiceAgentPortName`), not used | 13.0 |
| Entropy | `VZVirtioEntropyDeviceConfiguration` | 11.0 |
| Mac guests (not used) | `VZMacGraphicsDeviceConfiguration`, `VZMacGraphicsDisplayConfiguration` (`pixelsPerInch`), `VZMacPlatformConfiguration`, … | 12.0 |

### Entitlements and permissions

- `com.apple.security.virtualization` is the only entitlement VZ needs. It worked under an ad-hoc
  signature and under a self-signed certificate (Appendix B).
- Restricted entitlements, which need an Apple provisioning profile:
  - `com.apple.developer.accessory-access.usb` (USB passthrough);
  - `com.apple.vm.networking` (bridged networking; not used).
- vmnet's header: "The vmnet framework requires an entitlement to create or configure a network."
  On this Mac, creation succeeded with only `com.apple.security.virtualization` under an ad-hoc
  signature, and failed under the self-signed one.
- `VZNetworkBlockDeviceStorageDeviceAttachment` requires `com.apple.security.network.client` (its
  header). Not used.
- Permissions (TCC), each tied to the designated requirement:
  - microphone (`VZHostAudioInputStreamSource`; `NSMicrophoneUsageDescription`);
  - camera (AVFoundation; `NSCameraUsageDescription`);
  - files and folders, for shares under `~/Documents`, `~/Downloads` and `~/Desktop`;
  - notifications (`UNUserNotificationCenter`);
  - "Paste from other apps" (pasteboard reads; **to verify** on macOS 27).

  Screen recording, accessibility and input monitoring are not needed:
  - `VZVirtualMachineView` and the hypervisor's own view receive events as the key window;
  - the custom input path (C12) reads `NSEvent` and `NSTouch` in its own window. If capturing
    Command-Tab there needs an event tap, accessibility is added, and that is reported at C12.
  - Local Network is not needed for listening (**to verify**, R11.2).

## Appendix B. Probes run on the Mac, 2026-12-01

All were built against the 27.0 SDK. They were deleted afterwards, together with the scratch
signing key.

- Limits:
  - `VZVirtualMachine.isSupported` 1;
  - memory 4 MiB to 18,432 MiB;
  - CPUs 1 to 64;
  - `isNestedVirtualizationSupported` 1;
  - Rosetta availability "installed";
  - custom device shared memory regions at most 1.
- `validateWithError:` accepted:
  - EFI + virtio-blk;
  - one virtio-gpu with one scanout; two virtio-gpu devices;
  - virtio-snd with host input and output;
  - virtiofs with a multiple-directory share;
  - SPICE agent port;
  - traditional balloon;
  - vsock;
  - NAT;
  - nested virtualization;
  - USB keyboard and absolute pointer; the Mac keyboard and Mac trackpad on the generic platform;
  - XHCI;
  - `label`;
  - custom devices with IDs 16 (GPU, one 4 GiB shared region), 5 (balloon), 18 (input, two
    devices) and 24 (memory), once given a `VZCustomVirtioDeviceDelegateProvider`. Without a
    provider: "The device was missing a provider".
- `validateWithError:` refused: two scanouts on one device ("More than one scanout is configured").
- `validateSaveRestoreSupportWithError:` accepted every accepted stock configuration above. It
  accepted a custom device with `supportsSaveRestore = YES`, and refused custom devices without it
  ("Unsupported custom virtio device in configuration").
- `VZDiskImageStorageDeviceAttachment initWithURL:readOnly:error:` accepted an ASIF image made by
  `diskutil image create blank --fs none --format ASIF`, although the header says "Only RAW data
  disk images are supported". Booting from ASIF is untested (C7).
- vmnet:
  - `vmnet_network_configuration_create(VMNET_SHARED_MODE)`, a port forwarding rule, and
    `vmnet_network_create` returned `VMNET_SUCCESS` (1000) under an ad-hoc signature with only the
    virtualization entitlement.
  - The same binary signed with the self-signed certificate got `VMNET_FAILURE` (1001), repeatably.
- Signing:
  - Ad-hoc signatures of two builds with the same identifier had designated requirements of
    different `cdhash` values. This is the cause of today's lost permissions.
  - `rcodesign sign` (nixpkgs rcodesign 0.29.0) with one scratch self-signed certificate gave two
    different builds the same requirement, `identifier "org.example.probe" and certificate root =
    H"011e…"`, and `codesign -v` reported that each satisfies it.
- A scratch guest, run as above with the self-signed signature (`dev`'s kernel and initrd by direct
  boot, 512 MiB, no root disk):
  - It started and ran with a NAT device attached.
  - The balloon target was set while it ran.
  - It was paused and saved in 2.78 s (60 MiB).
  - It was restored by a new process in 1.75 s and resumed, and its console log continued.
  - A restore with 768 MiB instead of 512 MiB was refused ("failed to restore with error 'invalid
    argument'").
- Toolchain:
  - The Command Line Tools' linker rejected the 27.0 SDK's `.tbd` stubs ("unknown architecture";
    the stubs list `arm64e.x1-macos`).
  - A Nix derivation with `buildInputs = [ apple-sdk_27 ]` compiled, linked and ran the same probe.
  - objc2-virtualization 0.3.2 (2025-10-04) has the macOS 26 additions (`VZVmnetNetworkDeviceAttachment`)
    and none of the 27.0 ones.
- Guest facts (`dev`, read in place):
  - kernel 6.18.65, 4 KiB pages, systemd 262 with `systemd-ssh-generator`;
  - `virtio_snd`, `virtio_gpu`, `virtio_input`, `virtio_mem`, `test_power` as modules;
    `virtio_balloon` built in; `CONFIG_PAGE_REPORTING=y`;
  - `/dev/kvm` absent;
  - the disk advertises discard (`discard_max_bytes` 214748364800, granularity 512);
  - PCI virtio devices 1041 (net), 1042 (blk), 1043 (console), 1044 (rng), and 105a (fs) ×6.

## Appendix C. Earlier studies against the SDK

- 202 says "the owner's Mac is on macOS 26". It runs macOS 27.2.1, so the macOS 27 APIs are
  available now.
- 202 says that saving VZ machine state works for Linux guests "only in some cases (… unsupported
  graphics device)". On macOS 27, save-and-restore validation accepts virtio-gpu, virtiofs, sound,
  balloon, vsock, NAT, the SPICE port and XHCI, and a running Linux guest was saved and restored
  into a new process. That the save file is opaque stays true. Restoring on another Mac is still
  unverified, and this specification does not need it.
- 202 lists `VZCustomVirtioDevice` with `queue(at:)`, `guestMemoryMapping`, `sharedMemoryRegions` and
  `negotiatedFeatures`. That is confirmed. The SDK adds:
  - the device is a PCI device (class and subclass are required);
  - at most one shared memory region per device;
  - the delegate runs in the hypervisor's process;
  - devices take part in save and restore only through `supportsSaveRestore` and the delegate's
    save and restore methods.
- 202 says vmnet "needs root or the restricted `com.apple.vm.networking` entitlement". The macOS 26
  `vmnet_network_create` worked unprivileged with only `com.apple.security.virtualization` under an
  ad-hoc signature. It failed under an untrusted certificate.
- 202 proposes virtio-mem for a memory range. VZ has no hot-add, and a custom virtio-mem device
  cannot give the guest the device-memory region Linux's driver expects. This specification raises
  the ceiling to the Mac's maximum and uses the balloon instead.
- 201 says that VZ's graphics device "exposes only display count and size". More precisely: one
  scanout per device, several devices allowed, live resize, and no 3D.
- 201 says Rosetta needs a 4 KiB-page guest. `dev` has 4 KiB pages, and Rosetta is installed.
- The problem statement says the guest's disk has "no discard". The device advertises discard; what
  is unverified is whether the image file shrinks (R8.3).

## Appendix D. Baseline, measured 2026-12-01

`dev` under vfkit compared with the Mac, as given by the coordinator. The guest columns were measured
under a load of 9 to 16, so they are pessimistic.

- CPU, one thread:
  - SHA-256 of 2 GiB: guest 0.74 s, Mac 0.67 s;
  - a Python loop: guest 0.92 s, Mac 0.87 s.
- Network: guest to host round trip over NAT 0.3 ms. Reaching the guest through the relay: 1.5 s
  per connection.
- Disk: the table in R8. 20,000 small files:
  - created on the guest disk in 0.51 s and deleted in 0.13 s;
  - created on a share in 8.05 s and deleted in 2.67 s.
- Everyday commands: `rg` over a crates directory 15 ms on a share against 4 ms on the guest disk;
  `git status` 35 ms against 7 ms.
- Memory: the guest is fixed at 14 GiB. Five parallel Rust builds nearly exhausted it while the Mac
  kept about 4 GiB.
