# hypervisor: specification

The contract the implementation is built and checked against. Platform facts come from the macOS
27.0 SDK and from probes on the owner's Mac. They are listed in [EVIDENCE.md](EVIDENCE.md), cited as
E§A to E§L. "To verify" marks a claim that a named check settles.

**Terms.**
- *Mac*: the host, an M3 Pro (5 performance and 6 efficiency cores, 18 GiB) on macOS 27.2.1.
- *Guest*: one Linux virtual machine (NixOS, aarch64-linux).
- *Hypervisor*: this program. One macOS process per guest, running the guest through
  Virtualization.framework (VZ).
- *Configuration*: the TOML file that describes one guest.
- *Directory*: the guest's directory on the Mac. It holds `disk.raw` and everything the hypervisor
  keeps for that guest.
- *Agent*: the guest-side process. It talks to the hypervisor over virtio-vsock.
- *Guest module*: the NixOS module this flake exports.
- *Live*: applied to the running guest. *At restart*: applied when the guest next boots.
  *Refused*: not applied, with a reason.
- *Check*: an acceptance check. **A** checks run unattended in the harness; **O** checks need the
  owner's eyes, ears or hands.
- *Scratch guest*: a small NixOS guest the harness builds. It is never a guest the owner uses.

Guests are peers: each is one configuration and one process, and none is special. `dev` is named
only as the first guest, used for parity in C1.

## Decided by the owner

- **Signing: a self-signed certificate whose key the owner holds.** Every release then keeps one
  designated requirement (E§C). It rules out vmnet custom networks and USB passthrough; neither is
  used.
- **Headless first, and lightweight.** The screenless half is built and proven before any display
  work: reach, the home mount, memory, saved state, then sound and the clipboard. The owner lives
  in one guest, reached from a terminal on the Mac. At every choice the smaller design wins, and
  what the headless goal does not need is deferred with its reason ("Deferred" below).
- **The guest starts at login.** The owner logs in to macOS and is in the guest seconds later.
- **Working files live on the guest's disk.** Shared folders are for exchange with Mac applications.
  The guest's home appears on the Mac at `~/<name>` while the guest runs, as a volume named for the
  guest.
- **The Mac stays responsive while a guest is busy.** macOS keeps two cores and a memory reserve
  ("Derived").

## Decisions

- **Built on Virtualization.framework.** Every requirement maps to a VZ API or to a custom virtio
  device (`VZCustomVirtioDeviceConfiguration`, macOS 27.0; E§B, E§C).
- **Rust only.**
  - Bindings: objc2, with the dozen macOS 27 classes that objc2-virtualization 0.3.2 lacks declared
    by `extern_class!`.
  - Build: Nix with `apple-sdk_27` links against the 27.0 SDK (verified). The Mac's Command Line
    Tools cannot: their Swift 6.2.4 predates the SDK, and their linker rejects its stubs.
  - The custom devices are byte-level protocol code, and the GPU library, rutabaga_gfx, is Rust.
  - Only `vz` and `app` touch macOS. Everything else is tested on Linux.
- **One process per guest**, run by the launchd agent `local.hypervisor.<name>` in the login session,
  from `Hypervisor.app`, bundle identifier `local.hypervisor`. Windows, sound and permission prompts
  exist only in a login session.
- **Four commands:**
  - `hypervisor run <cfg>` runs the guest, as the launchd job;
  - `hypervisor plan <cfg>` prints live, at restart or refused for each property of a candidate
    file, against the running guest ("starts" if none runs). It changes nothing;
  - `hypervisor console <cfg>` attaches to the serial console;
  - `hypervisor connect <cfg> [port]` joins its standard input and output to a guest vsock port
    (default 22): `ssh -o ProxyCommand='hypervisor connect <cfg>' <user>@<name>`. It gets the
    virtio-vsock connection's descriptor from the running hypervisor and copies the bytes itself:
    no socket file, and no `nc` (macOS's caps ssh at about 270 MiB/s; handing ssh the descriptor
    with `ProxyUseFdpass` is faster still, but ssh then prints a `TCP_NODELAY` error at each login).

  The running hypervisor re-reads its file when it changes: it compares the file's inode, size and
  modification time every 250 ms, and a change runs at once the tick that otherwise decides memory
  every 2 s. belmont writes the file
  atomically, and that is its whole apply. `plan` exists because belmont's plan must say "restarts
  guest `<name>`" before anything is written, and only the running hypervisor can answer that.
  There is no apply verb and no reload signal.
- **Derived, never configured:**
  - CPU count: the Mac's cores less two, which macOS keeps (9 of 11 here). VZ exposes only a
    count, so the reserve is the one lever there is;
  - memory when `memory` is absent: the Mac's memory less the reserve of 2 GiB, at most
    `maximumAllowedMemorySize` (18,432 MiB here). The same reserve bounds what all guests together
    may hold (R3.3);
  - MAC address: `02` + sha256(name)[0..5], and C1's virtiofs tags: sha256(path)[0..36]. Both are
    belmont's formulas, so leases and mounts do not move;
  - EFI variables: recreated at each cold boot, kept across saved state;
  - machine identifier, the balloon target, and whether to restore.
- **One host↔guest channel, virtio-vsock**, which the hypervisor always dials
  (`connectToPort:`); nothing in the guest dials the Mac. Each guest port is a systemd socket unit:
  - 22: sshd (`sshd -i` per connection), reached on the Mac through `hypervisor connect`;
  - 1024: the agent, one process per connection, JSON lines on its standard input and output;
  - 1025: the input agent, the window's keyboard and trackpad on uinput devices;
  - 1026: the session agent, while a user's graphical session runs (a systemd user socket that is
    part of `graphical-session.target`), one process per connection as that user: the clipboard;
  - 445: the guest's home over SMB (E§G);
  - any other: a guest service's socket unit (`ListenStream=vsock::<port>`), reached through a
    `[[forward]]`.

  Reaching the guest never uses a network address.
- **Memory.** The machine has exactly the configured `memory`; the balloon only takes memory
  away. Measured on VZ (E§H):
  - the balloon negotiates deflate-on-OOM, so what it holds stays in the guest's `MemTotal` and
    shows as used, and the guest can take it back under pressure. A ceiling at the Mac's maximum
    with the balloon holding the difference gives a guest whose tools see 18 GiB with 16 GiB used
    and whose limit is not enforced, so that design is dropped;
  - what the stock balloon takes stays in the machine's footprint on the Mac (36 MiB came back
    of 776 MiB). So it does not return memory, and R3.2 and R3.4 are not met with it.

  The balloon's target (`targetVirtualMachineMemorySize`, set every 2 s because a target set
  before the guest's driver is up is not kept; 1 GiB moves in about 5 s) is therefore only the
  guest's limit: its `memory`, lowered live in the file or by the two-guest rule (R3.3), which
  keeps the guest from touching more. Raising `memory` above the size the machine started with
  applies at restart.

  Returning freed memory to the Mac is not possible on macOS 27: the guest's memory belongs to the
  framework's process, and a custom balloon that releases pages through `VZGuestMemoryMapping`
  (`MADV_FREE_REUSABLE`, `MADV_ZERO`, `MADV_FREE`, `msync(MS_KILLPAGES)`) lowered that process's
  footprint by 0 MiB of 1 GiB (E§H). Free page reporting cannot be built either: the framework
  gives a device no address for the guest's reported pages. R3.2 and R3.4 are therefore not met,
  and a guest keeps what it has touched until it restarts.
- **Stopping saves the machine state when it can be restored, and otherwise shuts down cleanly.** VZ
  refuses to restore into different hardware (verified, E§C). So hardware changes apply at restart,
  and everything else survives hypervisor upgrades and Mac reboots.
- **Display: one Mac window per guest display, normally full screen; niri is the only window
  manager.** C2 passed (E§J): the custom GPU (Venus on KosmicKrisp) presents into each window's
  `CAMetalLayer`, and the keyboard and trackpad reach the guest's uinput devices over vsock.
  niri composites with llvmpipe and only Vulkan clients reach the GPU (E§J, E§K, E§P); each
  window covers its screen without a full-screen space.
- **Clipboard through the session agent**; VZ's SPICE port offers only on/off.
  - In the guest, `hypervisor-agent session` is a clipboard manager through the compositor's
    `ext-data-control-v1` (niri 26.04 and sway 1.12 both have it, so `wlr-data-control` is not
    used). On the Mac, one thread owns `NSPasteboard` and reads its `changeCount` every 200 ms.
  - One connection carries everything (`core::clipboard`): JSON lines, `offer` when a side's
    clipboard changes, `want` and `file` requests answered in order by `data` and its bytes.
    vsock moves about 1 GiB/s (R1.4), so bulk data needs no connection of its own.
  - Text is `text/plain;charset=utf-8` ↔ `public.utf8-plain-text`, images `image/png` ↔
    `public.png`, files `text/uri-list` ↔ `public.file-url`: a file is named at the same path when
    the other side has a file there (a share at the same path), and is otherwise copied to
    `~/Downloads/clipboard/`. A side serves only files its own clipboard named.
  - A copy in the guest goes to the pasteboard at once; the pasteboard goes to the guest only when
    a guest client pastes, so the Mac's clipboard is read only then.
  - No echo: the hypervisor does not report its own writes, and the agent ignores the selection it
    set itself.
  - AppKit asks before a process reads the general pasteboard ("Paste from other apps", E§B); the
    harness uses a named pasteboard (`HYPERVISOR_TEST_PASTEBOARD`), which never asks and never
    touches the owner's clipboard.
- **Key remapping in the guest**; the hypervisor forwards raw key codes.
- **Disk: virtio-blk, caching `cached`, synchronization `full`** (E§O). `full` is the one mode
  whose guest flush reaches the Mac's permanent storage (R9.2): under `fsync` and `none` the guest
  makes 9,000 to 17,000 fsyncs/s against the Mac's 180 to 330 `F_FULLFSYNC`/s. `cached` puts the
  Mac's page cache under the image: writes and repeated reads run from it, above the Mac's own
  direct I/O; the cost is file cache on the Mac (a 2 GiB guest write adds 1.8 GiB), which macOS
  counts as available and reclaims first. NVMe is not used: it
  completes FUA writes at about 30,000/s, so ext4's commit block is not durable when fsync
  returns. A custom virtio-blk would not win: ext4 on a device without FUA flushes twice per
  fsync, and both flushes must be full syncs, which is where the guest's fsync rate stops.

## Configuration

```toml
name = "work"                # required; ~/<name>. A change is refused.
directory = "…"              # default ~/Library/Application Support/hypervisor/<name>. At restart.
disk_size = "200GiB"         # <directory>/disk.raw grows to at least this; never shrinks. At restart.
memory = "16GiB"             # default the Mac's memory less the reserve. Lowering is live; raising
                             # above the size the machine started with is at restart.
sound = { output = true, input = true }   # default both false. At restart.
home = true                  # mount the guest's home at ~/<name>; the guest names the user. Live.
nested_virtualization = true # /dev/kvm in the guest; default false. At restart. No saved state with it.
rosetta = true               # x86-64 binaries through Rosetta, when the Mac has it; default false. At restart.
displays = 1                 # one full-screen Mac window per display, with the GPU; default 0,
                             # headless. At restart. No saved state with displays.

[[share]]                    # a Mac directory, one virtiofs device under belmont's tag. At restart.
path = "/Users/dyl/Downloads"
read_only = false

[[forward]]                  # a TCP listener on the Mac carried to a guest vsock port. Live.
guest = 8080
listen = "127.0.0.1:8080"    # "<address>:<port>"; the Mac's LAN address reaches it from the LAN

[[usb]]                      # a disk image attached as USB mass storage (XHCI). Live.
image = "/path/to/extra.img"
read_only = false
```

Unknown keys are refused. `camera` arrives with its checkpoint ("Deferred").

The directory holds:
- `disk.raw`, `efi-variables`, `machine-identifier`;
- `machine.vzsave`, the saved state, and `machine.json`, the hardware and disk it depends on;
- `console.log`;
- `control.sock`, the socket `plan`, `console`, `connect` and other guests' hypervisors use.

The hypervisor logs to standard error; the launchd agent names the file.

## Requirements

Ranked by how much living in the guest depends on them. The check column gives the kind (A or O)
and the procedure. Baselines are today's guest under vfkit (E§D).

### R1. Reach, lifecycle and recovery

| | Requirement | Check |
|---|---|---|
| R1.1 | ssh reaches the guest over vsock without the relay | A: `time ssh -o ControlMaster=no -o ProxyCommand='hypervisor connect <cfg>' g true` under 100 ms (today 1.5 s) |
| R1.2 | That session is independent of anything belmont runs in the guest | A: a `while sleep 1; do date; done` session survives `systemctl restart belmont` in the guest |
| R1.3 | Reaching the guest causes no "find devices on local networks" prompt | O: on a fresh install, ssh, the home mount and the forwards prompt nothing, and Hypervisor is absent from Privacy › Local Network |
| R1.4 | vsock moves bulk data | A: `ssh -c aes128-gcm@openssh.com g 'head -c 2G /dev/zero' >/dev/null` at 500 MiB/s or more (ssh's default cipher, ChaCha20, is the bound at about 400 MiB/s) |
| R1.5 | The guest's home is at `~/<name>` while the guest runs, as the SMB share named `<name>` (so Finder labels it with the guest's name), and is unmounted before it stops. A mount point holding Mac files is left alone and reported; a mount left by a killed run is cleared at start | A: a file written in the guest is readable at `~/<name>` within 1 s; `mount` shows the share `<name>`; after SIGTERM, `mount` lists no `~/<name>` and the empty mount point is gone |
| R1.6 | At login the guest is there within seconds | O: log in; the guest's window is full screen with the session as left within 10 s of the desktop appearing. A: `run` to the agent's first message at most 5 s from saved state and 10 s cold, with vfkit's cold boot reported beside it |
| R1.7 | A serial console reaches a login prompt with the display, network and agent down; it is also written to `console.log` | A: with niri stopped and the interface down, `hypervisor console` shows `login:` and the login succeeds |
| R1.8 | A guest panic recovers alone | A: after `echo c > /proc/sysrq-trigger`, a new boot ID within 60 s, and `systemctl is-system-running` answers `running` |
| R1.9 | A hypervisor crash recovers alone | A: after `kill -9`, launchd restarts it, the guest boots within 60 s, and the journal shows no fsck repair beyond journal replay |
| R1.10 | Parity with belmont's script (E§F): missing share directories are created, the disk grows to `disk_size`, MAC and tags follow belmont's formulas | A: unit tests of the derivations against belmont's values for `dev`; `stat` of a grown image |

### R2. Identity and permissions

| | Requirement | Check |
|---|---|---|
| R2.1 | Every release has bundle identifier `local.hypervisor` and one designated requirement naming the certificate. Scratch builds are `local.hypervisor.scratch`, so they never share the owner's permissions | A: `codesign -d -r-` of builds from two commits prints identical lines with `certificate root`, not `cdhash` |
| R2.2 | A permission granted once survives three releases: microphone, camera, folders under `~/Documents`, `~/Downloads` and `~/Desktop`, access to network volumes (the home mount, asked at the first mount; E§H), notifications, and "Paste from other apps" (to verify that macOS 27 asks) | O: grant once, install three builds, and each feature works with no new prompt |
| R2.3 | Only the entitlements used | A: `codesign -d --entitlements -` lists only `com.apple.security.virtualization`; the hardened runtime is off |

### R3. Memory

| | Requirement | Check |
|---|---|---|
| R3.1 | The guest has its configured memory | A: with `memory = "16GiB"`, `lsmem` reports 16 GiB online; `free -b` total is reported beside it (the kernel's own reservation keeps it 2 to 4% lower, so the earlier 1% bound on `free` cannot hold on any Linux guest) |
| R3.2 | Freed memory returns to the Mac | A: after `stress-ng --vm 1 --vm-bytes 10G -t 60s`, the footprint of this guest's VZ XPC process falls 7 GiB or more within 60 s, and `kern.memorystatus_vm_pressure_level` is 1 |
| R3.3 | Guests share the Mac. Each running guest's effective limit is min(its `memory`, the Mac's memory − 2 GiB − the other running guests' effective limits). A guest whose full limit does not fit runs at the remainder, and grows back live when another stops. Start is refused below 2 GiB. Guests find each other through links `~/Library/Application Support/hypervisor/running/<name>` to their control sockets; unreachable links are ignored | A: two scratch guests with limits 12 and 8 GiB; the second runs at 4 GiB, `plan` shows `memory 8GiB -> 4GiB reduced: <first> holds 12GiB`, and it is at 8 GiB within 5 s of the first stopping |
| R3.4 | Under pressure on the Mac, a guest gives way to what it cannot free, never further | A: with 8 GiB anonymous in the guest, push the Mac to pressure level 2; the target falls within 30 s, with no guest OOM, and recovers after |
| R3.5 | Five parallel Rust builds finish | O: five concurrent `cargo build --release` finish with no OOM; the Mac never reaches pressure level 4 |
| E-mem | Measured: releasing a `VZGuestMemoryMapping` page through any `madvise` or `msync` call lowers the framework process's footprint by nothing (0 MiB of 1 GiB, E§H) | Done |

### R4. Display and GPU

| | Requirement | Check |
|---|---|---|
| R4.1 | Full screen at the panel's native resolution and scale | A: `niri msg outputs` shows 3024×1964 at scale 2. O: text is crisp |
| R4.2 | A window resize resizes the guest output | A: the new size in `niri msg outputs` within 1 s |
| R4.3 | Frames at the panel's refresh rate | A: during continuous animation, presented frames per second at least 120 less 5%. O: scrolling in Firefox is smooth |
| R4.4 | GPU acceleration: Venus (Vulkan over virtio-gpu) on KosmicKrisp, MoltenVK as fallback | A: `vulkaninfo --summary` names Venus on the Apple GPU; `vkcube` at the panel's rate. O: Firefox `about:support` shows hardware WebRender |
| R4.5 | More than one display | A: with a second Mac display, `displays = 2` gives two niri outputs in two full-screen windows (live with the custom GPU) |
| R4.6 | A display failure never takes the guest down | A: covered by R1.7 |

### R5. Keyboard and trackpad

| | Requirement | Check |
|---|---|---|
| R5.1 | Every key, including Command as Super and the shortcuts macOS normally takes, reaches the focused guest | A: posted `CGEvent`s arrive as the expected codes in `wev`. O: Command-Tab switches niri windows |
| R5.2 | Control-Option-Command-Escape always returns the keyboard to macOS | O |
| R5.3 | Layout, repeat and remapping are guest settings | A: the configuration has no keyboard key |
| R5.4 | Trackpad gestures arrive as a multitouch touchpad: a uinput device the agent feeds from vsock port 1025 (VZ's Mac trackpad is for macOS guests only, E§B; a custom virtio-input device cannot serve its configuration, E§J). Gestures the Mac's settings give to Mission Control stay with macOS | O: a three-finger swipe shows `GESTURE_SWIPE_BEGIN` with 3 fingers in `libinput debug-events` |

### R6. Sound

| | Requirement | Check |
|---|---|---|
| R6.1 | The microphone works in the guest | O: `arecord -d 3` while the owner speaks has an RMS at least 10 times silence, and its playback is intelligible |
| R6.2 | Output plays on the Mac's current device | O: `aplay` is heard, and follows a switch to headphones (to verify) |
| R6.3 | Latency is low | O: clicks played by the guest, speaker → microphone, return within 80 ms (`alsabat --roundtriplatency`; provisional; the first figure is reported). The Mac's output cannot be captured digitally without a new permission (E§L) |
| R6.4 | The microphone is live only while the guest records | O: the orange indicator is off within 2 s of `arecord` ending |
| R6.5 | Voice input for Claude Code works | O |

### R7. Clipboard

| | Requirement | Check |
|---|---|---|
| R7.1 | Text in both directions | A: text set on the pasteboard → `wl-paste` and `wl-copy` → the pasteboard, the same bytes within 500 ms. O: `pbcopy` → `wl-paste` and `wl-copy` → `pbpaste` on the general pasteboard |
| R7.2 | Images in both directions | A: a PNG set with `osascript` is `image/png` in the guest with the same dimensions, and the reverse. O: a Mac screenshot pastes into Firefox |
| R7.3 | Files in both directions | A: a Finder file is `text/uri-list` in the guest, naming a file with the same SHA-256 (by path under a share, else copied to `~/Downloads/clipboard/`), and the reverse |
| R7.4 | No echo or loops | A: one copy gives one `changeCount` step on the Mac and one selection event in the guest |

### R8. Live changes and machine state

| | Requirement | Check |
|---|---|---|
| R8.1 | One reconciliation, `plan(Option<&Running>, &Config) -> Plan`, used at start (`None`), on file change and by `plan`; rules per E§A | A: unit tests cover every row of E§A, on Linux |
| R8.2 | `plan` prints one line per changed property, `<property> <old> -> <new> live\|at restart\|refused: <reason>`, and exits 0 when nothing would be refused | A: a candidate changing memory, a share and `sound` prints exactly `live`, `live`, `at restart` |
| R8.3 | A live change keeps every session | A: writing the file with memory 14 → 16 GiB and a new share; `free` and `ls <share>` show the change within 5 s, the boot ID is unchanged, a `tmux` session survives |
| R8.4 | On SIGTERM, within 50 s (launchd sends SIGKILL 60 s after SIGTERM whatever `ExitTimeOut` asks, E§Q): unmount the home, then save `machine.vzsave` with the hardware record. If the file's hardware differs from the running one, or the machine has nested virtualization, press the guest's power button instead and wait up to 45 s for it to power off. Only a guest that has not powered off by then, or that cannot be asked, is stopped by force: synced through the agent if it answers, then cut off, with a `FORCED STOP` line naming why. Replacing the app or the file never stops a running guest: a new build or hardware applies at the next start | A: both branches (40); a hardware change powers the guest off cleanly and the next boot's fsck finds the root clean, and a stop 1 s after start is forced and logged, each within 55 s (46); the app replaced as belmont installs it while the guest runs (47) |
| R8.5 | Saved state is used only when valid, and once: the hardware record and the disk's inode, size and modification time must match. The save is deleted after a restore, because it holds the guest's memory. The clock is stepped after a restore | A: a restore succeeds; touching the disk while stopped makes the next start boot; a second start after one save boots |
| R8.6 | Upgrading the hypervisor keeps the guest | A: after installing a new build and `launchctl kickstart -k`, within 15 s the boot ID is the same, a `sleep infinity` is alive, and the agent reports the new version |
| R8.7 | The session survives a Mac restart | O: restart with Firefox open in the guest; after login, the same windows |

### R9. Disk

| | Requirement | Check |
|---|---|---|
| R9.1 | Within a stated factor of the Mac: fio, direct I/O, psync, queue depth 1, a 1 GiB file, the same jobs on the Mac on the same volume, medians of three interleaved rounds | A: sequential write ≥ 50% of the Mac, sequential read ≥ 50%, random 4k read ≥ 25%, 4k writes with fsync each ≥ 40% (fio's fsync on macOS is `F_FULLFSYNC`). Measured (check 66, load 3.3): 6,918 against 2,775 MiB/s; 8,827 against 2,775 MiB/s; 31,200 against 11,953 IOPS; 177 against 331/s (vfkit: 451 MiB/s, 1,161 MiB/s, 3,542 IOPS, 126/s). The owner's fsync target was 50%: an ext4 fsync is two full syncs on the Mac where fio's is one, so 50% is the limit itself; seven runs gave 0.45 to 0.58 (E§O), and the check allows 45% |
| R9.2 | Guest flushes are durable on the Mac | A: a guest flush costs one `F_FULLFSYNC`: 4k writes with fdatasync each run at most twice the Mac's `F_FULLFSYNC` rate (measured 1.00: 330 against 331/s). O (sudo): `fs_usage -f filesys` shows 1,000 or more full syncs on the image during 1,000 guest fdatasyncs |
| R9.3 | The guest sends the disk no discards, until discard through Virtualization.framework's virtio-blk is shown not to corrupt (E§O, 2026-12-02): the image does not shrink after deletes | A: `discard_max_bytes` of `/dev/vda` is 0, `fstrim` fails as not supported, and `du -k` of the image does not fall after a 1 GiB file is deleted |
| R9.4 | The guest treats the disk as an SSD (a udev rule in the guest module) | A: `lsblk -d -o ROTA,SCHED` shows `0 none` |
| R9.5 | Extra disks attach live as USB mass storage | A: adding `[[usb]]` makes `lsblk` list it within 5 s; removing it detaches it |

### R10. Shared folders

| | Requirement | Check |
|---|---|---|
| R10.1 | A share appears at the same absolute path in the guest: one virtiofs device with `VZMultipleDirectoryShare`, mounted at `/run/hypervisor/shares` and bind-mounted per path | A: `findmnt /Users/dyl/Downloads` shows the share |
| R10.2 | Adding and removing shares is live | A: a new `[[share]]` is listable within 5 s; the boot ID is unchanged |
| R10.3 | Read-only shares are read-only | A: `touch` fails with EROFS or EACCES |
| R10.4 | What fsync on a share does is known, and stated in the guest module's documentation (today 1,159/s, faster than the Mac's 324/s) | O (sudo): `fs_usage` counts the syncs that reach the file during 1,000 fsyncs |
| R10.5 | Small-file speed is reported, with no target | A: 20,000-file create and delete, `rg` and `git status`, on the guest disk and on a share |

### R11. Networking

| | Requirement | Check |
|---|---|---|
| R11.1 | Outbound network and DNS through VZ's NAT | A: `curl -sI https://cache.nixos.org` |
| R11.2 | Guest ports are reachable from the LAN: a TCP `listen` forward carries connections over vsock to a guest socket unit with `ListenStream=vsock::<port>`. No vmnet, no bridging | A: `curl http://<Mac LAN address>:8080/` from the Mac. O: the same from a phone, and whether the application firewall prompts at the first listen (to verify) |
| R11.3 | Forwards change live | A: a new `[[forward]]` answers within 2 s |

### R12. Time, power and notifications

| | Requirement | Check |
|---|---|---|
| R12.1 | The clock is right after sleep, resume and restore: the hypervisor sends its wall clock and the agent steps the clock | A: after a 120 s pause, within 100 ms of the Mac within 5 s. O: right after five minutes with the lid closed |
| R12.2 | The guest sees the Mac's battery, through the `test_power` module's parameters | A: `test_battery/capacity` matches `pmset -g batt` ±1 within 60 s; `ac_online` follows the power source |
| R12.3 | The Mac does not idle-sleep while the guest is busy (load above 1, or a systemd inhibitor) | A: `pmset -g assertions` lists `PreventUserIdleSystemSleep` from the hypervisor during `stress-ng --cpu 4`, and not 60 s after |
| R12.4 | Guest notifications appear as Mac notifications; the agent is `org.freedesktop.Notifications` | A: `notify-send` in the guest reaches the hypervisor within 5 s (scratch guests log it and never ask macOS). O: `notify-send hi` shows a Mac banner once the owner has allowed Hypervisor's notifications at the first prompt |

### R13. CPU, Rosetta, nested virtualization, camera

VZ exposes only `CPUCount`, so macOS places the virtual CPUs on performance and efficiency cores.

| | Requirement | Check |
|---|---|---|
| R13.1 | Every core but the two macOS keeps | A: `nproc` equals the Mac's `hw.ncpu` less 2 |
| R13.2 | Single-thread work within 15% of the Mac | A: `openssl speed -evp sha256` at 8192-byte blocks: the guest takes at most 1.15 times the Mac's time (a pipe from `/dev/zero` measures `head` and the pipe: 1.3 times there, with the hashing itself equal) |
| R13.3 | Work on all of the guest's cores within 15% of the Mac at the same thread count; a shortfall is reported, since no API can change it | A: `openssl speed -multi <nproc> sha256` at least 85% of the Mac's with the same `<nproc>` |
| R13.4 | x86-64 binaries run through Rosetta (`rosetta = true`, when `VZLinuxRosettaDirectoryShare` reports it installed; the hypervisor never installs it) | A: an x86_64-linux `hello` in the scratch image prints `Hello, world!`, also after a restore from saved state |
| R13.5 | KVM works in the guest with `nested_virtualization = true` (`isNestedVirtualizationSupported` is true here). Such a guest is shut down on stop, never saved: measured, its saved state restores into a guest that does not run (E§H). Inside it a VM's CPU-bound work and syscalls run at first-level speed and 2.5 to 4 times faster than TCG, but each exit to the VM's QEMU costs about 50 µs, so a VM that writes its log to an emulated serial port (NixOS tests send the journal there at debug level) is slower than under TCG; with its console on virtio-console it is not (E§N). The guest itself runs as fast with it as without. Virtualization.framework has no setting for it but the boolean, and vfkit's `--nested` measures the same | A: `/dev/kvm` exists; after stop there is no saved state and the next start boots. A minimal `nixosTest` with KVM is belmont's gate |
| R13.6 | The Mac's camera is a video device in the guest: AVFoundation, frames over vsock, `v4l2loopback` | A: `ffmpeg -f v4l2 -i /dev/video0 -frames:v 1 x.jpg` gives 1280×720. O: the camera light is on only while it is read |

### Not done, with the reason

- **USB passthrough**: it needs a restricted entitlement, and the owner rated it unimportant.
- **Pinning to performance cores**: no API.
- **Memory hot-add**: the ceiling is already the Mac's maximum.
- **Guest windows as Mac windows**: it would give two window managers.
- **Micro-VMs per agent**: excluded by the owner.
- **A custom virtiofs device**: working files are on the guest disk.
- **Secure Boot**: key management with no gain.
- **Touch ID for guest `sudo`**: a new security path with no capability gained.
- **Bluetooth devices**: no API; audio goes through the Mac's devices.
- **Bridged networking**: a restricted entitlement, and R11.2 suffices.
- **A snapshot command**: `cp -c disk.raw` while the guest is stopped is an APFS clone, and a
  configuration whose `directory` holds the copy boots it.

## Data on the Mac

A guest's data is `disk.raw`, a sparse raw file. Checks 60–62 and 64–66 (C9) measure each
statement on a scratch guest; the figures are in E§M and E§O.

- **A guest's fsync is durable on the Mac.** Synchronization `full`: "No synchronized data is lost
  on panic or loss of power" (SDK). `fsync` "does not ensure the data is moved from the disk's
  internal cache to permanent storage"; `none` "does not guarantee data integrity if any error
  condition occurs such as disk full on the host, panic, power loss". A guest's 4k overwrite with
  fdatasync (one flush) runs at the Mac's `F_FULLFSYNC` rate (330 against 331/s), and with fsync
  at half of it (177/s): ext4 flushes twice per fsync (before and after its commit block), and
  each flush is a full sync on the Mac (R9.2). Check 66.
- **The Mac's page cache holds the image** (caching `cached`). A guest write completes once it is
  in the Mac's memory and reaches the SSD when macOS writes it back or at the guest's next flush,
  as with a disk's write cache.
- **A hard stop is a power loss for the guest.** After `kill -9` of the hypervisor the root mounts
  with journal replay only; every record whose fsync returned is on disk; what the guest had not
  yet written back is lost (the last 5 s: 0.5 million of 3.1 million records written in 30 s
  without fsync). Check 60.
- **The ESP is not mounted** in the scratch guest (systemd's `/boot` automount masked, the boot
  loader's random seed not installed), so a hard stop leaves nothing for fsck to repair (R1.9). A
  guest that mounts the ESP read-write sees `fsck.fat` clear the FAT dirty bit after a hard stop.
- **Stop syncs before it saves.** The hypervisor asks the agent to `sync(2)`, then saves. A save
  that is not used (the disk touched or cloned, the save deleted) then boots with everything
  written before the stop on disk: 4,768 of 3.7 million records lost, those written between the
  sync and the pause. The sync took 0.1 s of a 4.9 s stop. Check 61.
- **A full guest file system** leaves ssh and systemd running; deleting files recovers it. Check 62.
- **The Mac's volume full** is not tested on the owner's Mac. `disk.raw` is sparse (`ls -l` shows
  `disk_size`, `du` the blocks written), so a guest write can need space the Mac no longer has;
  under `full` the write fails to the guest as an I/O error, and ext4 turns read-only once a journal
  write fails. The Mac's free space should exceed the sum of each guest's `disk_size` less its `du`.
- **The guest sends no discards.** On 2026-12-02 `dev`'s root reported inode checksum errors
  2.5 minutes after its first fstrim (58.9 GiB discarded), and the guest panicked. Until a check
  shows discard through Virtualization.framework's virtio-blk leaves every file intact, the guest
  module sets the disk's discard limit to 0, so the block layer refuses fstrim, the `discard`
  mount option and blkdiscard, and `fstrim.timer` is off. The framework has no setting to withhold
  discard from the device. `disk.raw` therefore keeps the blocks the guest has freed (R9.3).
- **Snapshots are APFS clones.** `cp -c disk.raw` takes 3 ms for the scratch image and 10 ms for a
  200 GiB sparse file (check 65). A clone has another inode, so the saved state never restores into
  it: it boots as after a stop with an unused save. `machine.vzsave` and `machine.json` stay with
  the original.
- **Time Machine** copies a changed file whole on every backup, so a 200 GiB image that changes is
  copied whole each time, and an excluded file still sits in the volume's local snapshots. The
  owner decides: exclude the guest's directory (System Settings or `tmutil addexclusion`) and keep
  clones instead. On the owner's Mac today: no backup destination, no local snapshots.
- **Sleep and wake.** Each 2 s tick, a wall clock more than 10 s ahead of the last tick steps the
  guest's clock through the agent (R12.1). O: close the lid for five minutes, open it, and within
  5 s `ssh g date +%s.%N` is within 0.1 s of `perl -MTime::HiRes=time -e 'printf "%.3f\n", time'`.

## Architecture

| Crate | Interface | Runs on |
|---|---|---|
| `core` | `Config::parse`; `clipboard::{connect, Peer}`, the clipboard's connection, for both sides; `Config::hardware() -> Hardware` (`Eq`, what saved state depends on); the derivations (MAC, tag, `memory::effective`); `plan(Option<&Running>, &Config, &Host, &[Peer]) -> Plan`, `Plan: Display` (R8.2); `memory::Controller::target` (not wired, see "Memory"); `protocol::{ToGuest, ToHost}` as JSON lines | Linux and Mac |
| `vz` | `Machine::{start, save, request_stop, stop, set_memory, connect, attach, detach}` over objc2-virtualization; `host()`, `pressure()`, `power()` (IOKit's power sources), `notify()` (`UNUserNotificationCenter`); `pasteboard::Pasteboard` over objc2-app-kit | Mac |
| `hypervisor` | The binary: `run` (one loop: signals, the machine's stop, a 2 s tick), `plan`, `console`, `connect`; the control socket, the loopback forward for SMB, the home mount, the console, the clipboard | Mac (its modules but `run` and `clipboard` are tested on Linux) |
| `agent` | The guest side of `protocol`: memory figures, the clock, the power supplies and notifications; `notifications`, the guest's notification server; `session`, the guest side of `clipboard` | Linux |
| `harness` | The `hypervisor-test` binary | Mac |

Custom virtio devices (`devices`) arrive with the display checkpoints. Unsafe code lives only in
`vz`. Each site carries `#[expect(unsafe_code, reason = …)]`,
so `rg 'expect\(unsafe_code'` is the review list.

**Packaging.**
- `nix build .#hypervisor` (aarch64-darwin, `apple-sdk_27`) produces an unsigned `Hypervisor.app`.
- `nix run .#install` (the package `hypervisor-install`) creates the self-signed certificate and
  its key when missing, in `~/Library/Application Support/hypervisor/identity/`, and places the app
  at `~/Applications/Hypervisor.app` signed with nixpkgs' `rcodesign`, with R2.3's entitlements and
  an Info.plist carrying the usage descriptions and the version. It asks nothing and is idempotent.
- The key never enters the store.

**Boundaries.**
- **belmont's Mac module shrinks to, per guest:**
  - writing one configuration file;
  - one launchd agent (`Program` = `hypervisor run <file>`, `RunAtLoad`, `KeepAlive` with `PathState`
    on `disk.raw`; launchd caps `ExitTimeOut` at 60 s, which R8.4's 50 s stop fits);
  - creating the directory, if it is outside the owner's home;
  - installing and signing the app, and calling `hypervisor plan` from its plan.
- **belmont hands over:** name, directory, disk size, memory, shares, home user, forwards.
- **The hypervisor derives the rest.**
- **Deleted from belmont:**
  - the 90-line script in `nix/darwin/guests.nix`;
  - vfkit and curl;
  - the MAC and lease derivation;
  - `shares.nix`'s tag;
  - `nix/nixos/homes.nix`;
  - the share mounts in `nix/nixos/configuration.nix`.

  E§F maps each line of the script to its replacement.
- **The guest module ships:**
  - the agent, on vsock port 1024;
  - sshd on vsock port 22 (a socket unit of its own, `sshd -i` per connection);
  - the home export (smbd on 127.0.0.1:445 behind `systemd-socket-proxyd` on vsock port 445, E§G),
    as the share named for the guest's host name, for the user in its one option, `hypervisor.home`;
  - kernel modules (the vsock transport, virtiofs, the balloon, `virtio_snd`, and `test_power`,
    whose battery and adapter the agent sets to the Mac's);
  - the notification server: `hypervisor-agent notifications`, D-Bus activated as the user unit
    `hypervisor-notifications`, leaving each notification in `/run/hypervisor/notifications` for
    the agent;
  - Rosetta when the hypervisor shares it: the virtiofs tag `rosetta` mounted at `/run/rosetta`
    and registered with binfmt_misc (a unit skipped when the tag is absent);
  - with their checkpoints: share mounts, the SSD udev rule (no discards).

  belmont's cluster roles are not this project's concern.

## Checkpoints

Headless first: C1, C3, C4, C6 and C7 come before anything with a window. C2 and C5 (GPU, display,
input) follow the headless set, then C8 to C11. Each checkpoint ends with the harness output of
its checks.

| | Adds | Checks | Decides or leaves |
|---|---|---|---|
| C1 Parity | Workspace, flake, signing and install, harness, scratch image. `run` with vfkit's devices (EFI, virtio-blk, NAT with the derived MAC, console, rng, one virtiofs per share with the derived tag), vsock forwards, the home mount over vsock, SIGTERM unmount and stop, `console`. The guest module (sshd, home export) | R1.1–R1.5, R1.7, R1.10, R2.1, R2.3, R11.1, R13.1–R13.3. A: `lspci -n` shows 1041, 1042, 1043, 1044, 105a and 1053. O: `dev` runs under the hypervisor with its shares and `~/dev`, then under vfkit again | Leaves display, sound, live memory, live changes, saved state |
| C2 GPU spike, one session | A custom virtio-gpu (ID 16, one shared memory region), rutabaga_gfx and virglrenderer's Venus on KosmicKrisp, presented in a `CAMetalLayer` window; a scratch guest with niri and Firefox | R4.1, R4.3 and R4.4 measured and reported, pass or not | **Passed for Vulkan** (E§J): Venus on the Apple GPU in the guest, 715 to 879 frames per second offscreen at 3024×1964 against lavapipe's 66 to 391. GL (zink) and the compositor do not reach the GPU: the macOS renderer exports no dma-buf. C5 builds the custom GPU and custom input; VZ's graphics device and view are never used |
| C3 Memory and live changes | Ceiling, balloon, controller, the two-guest rule, the agent (hello, memory), `plan`, re-reading on file change, E-mem | R3.1–R3.4, R8.1–R8.3, R11.3. O: R3.5 | Leaves saved state |
| C4 Saved state and login | Save on stop, restore on start, the clock step, the launchd agent at login | R8.4–R8.7, R1.6, R1.8, R1.9, R12.1 (pause) | |
| C5 Display and input | Per C2: the custom GPU (2D and 3D), custom virtio-input keyboard and touchpad, live displays, and save and restore for both devices; or the stock path | R4.1–R4.6, R5.1–R5.4, R1.7 with the display up, C4's checks with a display | |
| C6 Sound | virtio-snd on the Mac's default devices; the first permission prompt | R6.1–R6.5, R2.2 (microphone) | |
| C7 Clipboard | Pasteboard watching, data-control, bulk transfers | R7.1–R7.4, R2.2 (pasteboard) | |
| C8 Shares | One virtiofs device, same paths, live; the guest moves from belmont's mounts to the module's | R10.1–R10.5, R2.2 (folders) | |
| C9 Disk | The fio matrix and defaults, discard (and the custom blk if needed), the SSD rule, ASIF if better, USB mass storage | R9.1–R9.5 | |
| C10 Time, power, LAN | Wake clock step, battery, the sleep assertion, notifications, TCP forwards | R12.1–R12.4, R11.2, R2.2 (notifications) | |
| C11 Rosetta, nested, camera | The configuration booleans; the camera over vsock | R13.4–R13.6, R2.2 (camera) | |

### Deferred, with the reason

- **GPU composition and GL (R4.3 at the panel's rate, R4.4's hardware WebRender)**: zink on
  Venus runs on KosmicKrisp, but KosmicKrisp renders into no linear image and a dma-buf is
  linear, so niri cannot composite on the GPU (E§P).
- **Live shares (R8.3's share, R10)**: C1 keeps belmont's one device per share so `dev` boots
  unchanged; C8 replaces them with one device and makes shares live.
- **Returning memory to the Mac (R3.2, R3.4, E-mem)**: not possible on macOS 27 (see "Memory").
- **Raising `memory` live**: no hot-add, and a balloon held under a higher ceiling is not a limit
  (see "Memory"); it applies at restart, which saved state makes cheap for everything but the size.
- **`hypervisor.log`**: standard error is the log; launchd names the file.
- **Clipboard without a graphical session**: data-control needs a Wayland compositor in the
  guest. In a terminal the clipboard is the terminal's (OSC 52), which needs nothing from the
  hypervisor. The scratch guest runs a headless sway session for the C7 checks.
- **R1.9 under launchd, R1.6 at login**: the harness adds no launchd job on the owner's Mac; it
  restarts the process itself. The launchd agent is belmont's (BELMONT.md).

## Steering

**Rules for an implementing agent.**
1. **Done is the output of `hypervisor-test run <checks>` on the Mac, pasted unedited.** O checks are
   listed as waiting.
2. **Only scratch guests**, under `/tmp/hypervisor-test/<run>/` (short: a Unix socket's path is at
   most 104 bytes). Never start, stop or read a guest
   the owner uses, and never touch `/var/lib/belmont`.
3. **Memory is scarce.** No scratch guest starts below 25% free memory (`memory_pressure`). Scratch
   guests get 2 GiB unless a check says otherwise.
4. **The owner's hands are asked for, never assumed:** permissions, listening and looking, the lid,
   `sudo`, switching a real guest. Never change System Settings.
5. **A failed check is reported** with its ID, command, expected and measured values, log path, and
   one sentence on the cause. Thresholds and requirements change only by the owner's decision.
6. **The SDK is ground truth.** Use an API only after reading it in the 27.0 SDK headers. Settle any
   doubt with a probe, and keep the probe in the harness as a check.
7. **Builds.** Linux crates are built and tested on a Linux guest. The Mac binary is built only with
   Nix on the Mac (`belmont exec laptop -- …`).
8. **Commits.** Conventional commits, no attribution trailers, one checkpoint per branch.

**Harness (built in C1).**
- `hypervisor-test run [CHECK…]`:
  1. clones the scratch image into a run directory;
  2. writes a configuration;
  3. starts `hypervisor run` as a child process with `HOME=<run>/home`, as every hypervisor command
     of the run, so a scratch guest registers and mounts its home there, never beside the owner's
     guests;
  4. waits for ssh over vsock;
  5. runs `checks/<ID>.sh` for each named check, or for every check up to the current checkpoint.
- Each script has a header (`requirement`, `needs: A|O`, `threshold`). It gets `$GUEST` (an ssh
  command), `$HV` and `$CFG`, prints `measured: <value>`, and exits 0 on a pass.
- Output: a table of check, result, measured value, threshold and log, plus `results.json`.
- O checks print instructions and wait for y, n or a note. `--unattended` skips them.
- A check that compares with the Mac runs the Mac's side itself (R13.2, R13.3, the disk modes).
- Checkpoint `M` checks only measure, and always pass: start from saved state and cold, stop with
  save and the save's size, ssh connection time, and the idle CPU of the hypervisor and its VM
  process. They are the before and after of each hill-climbing round (EVIDENCE §I).
- The clipboard checks (C7) need the login session, which has the pasteboard: the harness then
  runs as a launchd agent in `gui/<uid>`; from an ssh session they fail with `needs the login
  session`. The harness's hypervisor uses a named pasteboard (`HYPERVISOR_TEST_PASTEBOARD`).
- Checks that need the microphone are O checks: the permission is the responsible process's, which
  for a harness started from a terminal is the terminal (E§L).
