# Evidence

What SPEC.md's decisions rest on. It covers the macOS 27.0 SDK headers, the probes run on the owner's
Mac on 2026-12-01, the guest as measured that day, and where the two earlier studies
(`201-firefox-gpu.md` and `202-embedded-hypervisor.md`) are contradicted. SPEC.md cites sections
by letter.

## A. What Virtualization.framework allows while a guest runs

Each row gives the evidence for SPEC.md's live-change rules (R8).

| Property | Live? | Evidence |
|---|---|---|
| Memory limit | Live, up to the ceiling | `VZVirtioTraditionalMemoryBalloonDevice.targetVirtualMachineMemorySize` is readwrite (11.0); set on a running guest in the probe. |
| Memory ceiling | Never changes: derived as the Mac's maximum at every start | `memorySize` exists only on `VZVirtualMachineConfiguration`. No hot-add API. A custom virtio-mem device validates, but Linux's virtio-mem needs a guest-physical region the custom device API does not expose (only one shared memory region behind a PCI BAR whose address the host is not told). |
| CPU count | Never changes: derived | `CPUCount` exists only on the configuration. |
| Shared folders | Live (set, add, remove, read-only per folder) | `VZVirtioFileSystemDevice.share` readwrite (12.0) with `VZMultipleDirectoryShare`. |
| Number of virtiofs devices, Rosetta | At restart | `directorySharingDevices` exists only on the configuration. Setting a Rosetta share on a running device raises an exception. |
| Directory (and so the disk), disk size | At restart | `storageDevices` exists only on the configuration. Attachments are immutable, with no capacity-change API. |
| Extra disks | Live, as USB mass storage | `VZUSBMassStorageDevice` is "hot-pluggable" via `-[VZUSBController attachDevice:completionHandler:]` (15.0). |
| Discard | Always on, not configurable | The device advertises it (measured in the guest). No API. |
| Network attachment | Live | `VZNetworkDevice.attachment` readwrite (12.0). Not exposed in the configuration, because NAT is always used. |
| MAC address | Derived from the name, never changes | `MACAddress` exists only on `VZNetworkDeviceConfiguration`. |
| Port forwards (Unix and LAN) | Live | Host-side listeners over vsock: `-[VZVirtioSocketDevice connectToPort:completionHandler:]`. |
| USB passthrough | Not done | `VZUSBPassthroughDeviceConfiguration` (27.0) needs the restricted `com.apple.developer.accessory-access.usb`, which a self-signed identity cannot carry. |
| Guest's home on the Mac | Live (`home`) | The SMB mount over a vsock forward is host-side (§G). |
| Sound streams | At restart | `audioDevices` exists only on the configuration. `VZVirtualMachine` has no runtime sound property. |
| Display resolution | Live | `-[VZGraphicsDisplay reconfigureWithSizeInPixels:error:]` (14.0). `VZVirtualMachineView.automaticallyReconfiguresDisplay`. |
| Display scale | Live, set in the guest | Not a device property. The agent sets niri's output scale from the Mac screen's `backingScaleFactor`. |
| Number of displays | At restart on the stock device. Live on the custom GPU (C5) | `graphicsDevices` exists only on the configuration. A custom virtio-gpu enables scanouts by itself. |
| Clipboard, notifications, time, battery, camera | Live | Agent features over vsock. |
| Nested virtualization | At restart | A `VZGenericPlatformConfiguration` property. |

## B. SDK evidence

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
  signature and under a self-signed certificate (§C).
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
  - "Paste from other apps" (reads of the general pasteboard; AppKit asks by default, §J).

  Screen recording, accessibility and input monitoring are not needed:
  - `VZVirtualMachineView` and the hypervisor's own view receive events as the key window;
  - the custom input path (C5) reads `NSEvent` and `NSTouch` in its own window. If capturing
    Command-Tab there needs an event tap, accessibility is added, and that is reported at C5.
  - Local Network is not needed for listening (**to verify**, SPEC R11.2).

## C. Probes run on the Mac, 2026-12-01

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
  disk images are supported". Booting from ASIF is untested (SPEC C9).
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

## D. Baseline, measured 2026-12-01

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

## E. Earlier studies against the SDK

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
  is unverified is whether the image file shrinks (SPEC R9.3).

## F. What belmont's guest script does today, and where each part goes

`nix/darwin/guests.nix` in belmont (0.66.0) runs each guest from a launchd daemon whose script
does the following.

| Today (shell in `guests.nix`) | In the hypervisor |
|---|---|
| `mkdir -p` each shared folder on the Mac | `run` creates missing share directories |
| `truncate --size='>…'` grows `disk.raw` | `run` grows the image to `disk_size`, never shrinks it |
| vfkit with every core, `--memory`, EFI variables created anew each start, virtio-blk, NAT with MAC `02` + sha256(name)[0..5], virtio-serial to `console.log`, virtio-rng, one virtio-fs per share with tag sha256(path)[0..36] | The same devices. The MAC and tags use the same formulas, derived by the hypervisor. EFI variables are recreated at each cold boot and kept across a saved state. |
| awk over `/var/db/dhcpd_leases` to find the guest's address by MAC, then `nc -z` on port 445 | Not needed. The home is reached over vsock, so no address is looked up |
| `mount -t smbfs //guest:@<ip>/<user> ~/<guest>`, skipped if the mount point holds files | The same mount through `127.0.0.1:<port>`, which the hypervisor forwards to guest vsock port 445 |
| `umount`, then `umount -f`, then `rmdir`, before stop and after vfkit exits, and once at start for a mount left by a killed run | The same order, as typed functions with unit tests |
| SIGTERM: unmount, then `curl` vfkit's REST socket `{"state":"Stop"}` | SIGTERM: unmount, then save state or request a guest stop (SPEC R8.4) |
| `KeepAlive.PathState` on the disk, `ExitTimeOut = 120`, stderr to `vfkit.log` | The launchd agent belmont writes (SPEC, "Boundaries") |

Guest side today: `nix/nixos/homes.nix` (Samba serving each shared user's home to `_gateway` on port
445, guest-only, `fruit` and `streams_xattr`), and the share mounts in `nix/nixos/configuration.nix`.
Both move into this repository's guest module.

## G. Mechanism for the guest's home on the Mac

- Virtualization.framework's directory sharing only exports Mac directories into the guest.
  `VZDirectorySharingDeviceConfiguration`, `VZSharedDirectory` and `VZVirtioFileSystemDevice` all
  take host URLs, and no API serves guest files to the Mac. So virtiofs in the other direction is not
  available.
- macOS has no FUSE. A file system of our own (FSKit) would be a second file-system implementation
  to carry.
- So the mechanism stays SMB, as belmont runs it today, with the transport moved off the network:
  - In the guest, smbd listens on 127.0.0.1:445 only, and a systemd socket unit
    (`ListenStream=vsock::445`) runs `systemd-socket-proxyd 127.0.0.1:445`.
  - On the Mac, the hypervisor listens on 127.0.0.1 at a port it derives, carries each connection
    to guest vsock port 445, and mounts `smb://guest@127.0.0.1:<port>/<user>` at `~/<name>`.
- What this removes: the DHCP lease lookup, the guest's firewall opening for 445, and any traffic
  to a LAN-class address, so no Local Network prompt.
- The cost: the loopback port is reachable by every local process. The Mac has one user, and the
  share is the guest user's home with that user's rights, as today.

## H. Measured while building the headless set, 2026-12-01

Scratch guests on the owner's Mac under the hypervisor, signed with a scratch self-signed
certificate.

- **The balloon negotiates deflate-on-OOM.** The guest's balloon device shows feature bits
  `101000…` (bit 0 `MUST_TELL_HOST`, bit 2 `DEFLATE_ON_OOM`; no statistics queue, no free page
  hinting or reporting). With a 16 GiB balloon under an 18 GiB machine, `MemTotal` stayed
  18,356,104 kB, `free` showed 16,892 MiB used, and `/proc/meminfo` had `Balloon: 16777216 kB`.
  So the balloon's pages count as used, and the guest may take them back under memory pressure.
- **What the stock balloon takes stays in the machine's footprint.** In a 2 GiB guest that had
  touched all of its memory, a 776 MiB balloon lowered the VM process's physical footprint by
  36 MiB in 60 s (Mac at pressure level 2), and a 616 MiB balloon by nothing in two minutes (level
  1; `footprint` showed 1,709 MB dirty and 0 B reclaimable, `vmmap` 1.6 GiB of it compressed).
- **The Mac sits at memory pressure level 2** (`kern.memorystatus_vm_pressure_level`) with about
  7 GiB in the compressor while the owner's 12 GiB guest runs under vfkit.
- **A balloon target set before the guest's driver is up is not kept.** Set once at start,
  `Balloon:` stayed 0 for 195 s; set again later, the balloon reached 15 GiB within 30 s. It
  moves about 1 GiB in 5 s, and the guest stays responsive throughout.
- **A vsock connection ends when its `VZVirtioSocketConnection` is released**, even when its
  descriptor was duplicated first. With the object dropped after `dup`, 6 of 40 ssh connections
  closed before the banner (the guest's sshd logged `banner exchange: … Broken pipe`); with the
  object kept for the connection's life, 60 of 60 succeeded.
- **ssh throughput, 2 GiB of zeros from the guest:** through `nc -U` to a forwarded Unix socket
  272 MiB/s; through `hypervisor connect` 1,045 MiB/s; ssh to itself inside the guest 670 MiB/s.
  With `ProxyUseFdpass` ssh prints `setsockopt TCP_NODELAY: Operation not supported on socket` at
  each connection.
- **ssh connection time:** 0.06 to 0.10 s through `hypervisor connect`; 0.14 s from the guest to
  itself over loopback. The time is OpenSSH's own handshake and session setup.
- **Nested virtualization and saved state do not combine.** With `nestedVirtualizationEnabled` the
  guest has `/dev/kvm` (`kvm [1]: Hyp nVHE mode initialized successfully`). Saving and restoring
  such a machine both report success, but the restored guest answers neither ssh nor the agent
  within 120 s (four of four attempts). An ssh round trip also took 0.16 s instead of 0.04 s.
- **Saved state:** a 2 GiB guest saves in 2 to 11 s (247 MB file) and a new process restores it;
  the agent answers 2.9 s after the start from saved state and 8.3 s after a cold boot.
- **Linux `splice` between a socket and a pipe can stall** (`std::io::copy` on Linux): the console
  copies with read and write.
- **Rosetta and saved state combine.** With `VZLinuxRosettaDirectoryShare` as a virtiofs device
  (`availability` is `installed` here), an x86_64-linux `hello` runs in the guest, and again after
  a save and a restore (same boot ID). binfmt_misc is mounted only by NixOS's binfmt units, which
  exist only when the system has registrations: without them `systemd-binfmt` registers nothing
  and still exits 0.
- **The home mount waits for a permission** (2026-12-02). When the hypervisor is a launchd job's
  own program, tccd attributes its `mount_smbfs` to the app and asks for "access files on a network
  volume" (kTCCServiceSystemPolicyNetworkVolumes, `AUTHREQ_PROMPTING subject=local.hypervisor`):
  the mount waits for the answer, and so did the run loop, with SIGTERM unanswered. Started through
  `belmont exec` the mount is `belmont-launcher`'s, which has the permission; under `/bin/sh` tccd
  does not prompt, and it mounted in 1 s. Each command of the home mount now has a deadline
  (`mount_smbfs` 10 s, `mount` and `umount` 5 s) and is killed when it misses it;
  `mount_smbfs -N` never asks for a password.
- **USB mass storage and saved state combine.** With a `VZXHCIControllerConfiguration` in the
  configuration and a disk image attached at run time (`attachDevice:`), the machine saves and a
  new process restores it with the disk still attached (`lsblk` shows it as `usb`); attaching shows
  the disk in the guest in 3 to 5 s, detaching removes it in under 1 s.

### H.1 A custom balloon releasing through `VZGuestMemoryMapping`, 2026-12-02

A custom virtio balloon (branch `balloon`) inflated to the target in a 2 GiB scratch guest and
released each page it took. Footprint of the framework's process (`footprint -p`), pressure level 1,
target forced so the controller did not move it:

| Release call | Booted | After `stress-ng --vm-bytes 1G`, freed | Balloon holding that 1 GiB |
|---|---|---|---|
| `MADV_FREE_REUSABLE` | 734 MB | 1748 MB | 1749 MB |
| `MADV_ZERO` | 739 MB | 1742 MB | 1749 MB |

`MADV_FREE` and `msync(MS_KILLPAGES)` also lowered nothing; no call returned an error. Under
`MADV_ZERO` the region's compressed pages grew from 660 MiB to 1.2 GiB while the footprint stayed
put. The mapping is a view of memory the framework's process owns, which no call from this process
discards. Free page reporting and free page hinting hand the device buffers to write into, which
`VZVirtioQueueElement` exposes only as a copy, never an address. Raw output:
`~/notes/transcripts/000-belmont/claude/agents/220-hypervisor-balloon-probe3.txt`.

## I. Hill-climbing, 2026-12-02

Each round is one change, measured with the harness's checkpoint `M` (`70-boot`, `71-ssh`,
`72-idle`) on the Mac, the build before and the build after run alternately (ABAB), debug builds,
the scratch image built from main at 00:59. The Mac was shared with `dev` and four other agents'
builds and guests: load average 8 to 22. A round is kept only if it wins on every sample; a climb
stops after two rounds that bring nothing.

Baseline (main 4ca9bf4, 6 runs):
- run to first ssh, cold: 6.6 to 8.2 s (13.6 s once at load 21). The guest's own account
  (`systemd-analyze`): firmware 0.08 to 0.34 s, loader 0.22 to 0.92 s, kernel 0.14 to 0.30 s, initrd
  2.8 to 6.1 s, then 2.6 s of userspace to `sysinit.target`, after which the vsock ssh socket
  listens. The agent answers 6.2 to 8.5 s after the start.
- run to first ssh from saved state: 0.9 to 1.9 s; twice under load the restored guest stalled
  (24.6 s, and 66.8 s before the agent answered), and an ssh started during the stall waited for
  its banner indefinitely (the harness's ssh now gives up after 10 s and retries).
- stop with save: 2.1 to 11.7 s, of which the home's unmount is at most 0.1 s and pause plus save
  the rest; the save is 148 to 160 MiB for a 2 GiB guest.
- ssh connection and `true`: median 0.06 to 0.18 s (0.40 s at load 18).
- idle, home unmounted, 60 s: hypervisor 0.02 to 0.03% of a core; VM process 0.9 to 1.5%. With the
  home mounted, two samples of 60 s showed the hypervisor at 5 to 6.5% and the VM process at 29 to
  110% while the guest's load stayed at 0.1: something on the Mac read the mounted home.

Rounds (change; before; after; kept or dropped):
1. Idle: the balloon target set only while the agent has not answered, on each connection's first
   answer and on a change, instead of on every tick; VM process idle 0.82 and 1.48% of a core
   before, 0.77 and 0.90% after, hypervisor 0.02 to 0.05% both; dropped (within the spread).
   The idle climb stops here: the hypervisor's own idle share is at most 0.05% of a core, and the
   VM process's 1% is the guest's own timers.

What the hypervisor controls of a cold start. Of the scratch guest's 6.6 to 8.2 s to ssh, the
hypervisor's part is the machine's creation and the firmware (0.08 to 0.34 s) and the disk reads of
the loader (0.22 to 0.92 s, the kernel and initrd through the firmware's virtio-blk); the rest is
the guest's initrd and systemd. `dev`'s own boot under the hypervisor (`systemd-analyze` read in
`dev`): firmware 0.09 s + loader 5.16 s + kernel 0.22 s + initrd 3.83 s + userspace 7.27 s =
16.6 s to `multi-user.target`. Of the loader's 5.16 s, 5 s is systemd-boot's menu timeout
(`boot.loader.timeout`, NixOS's default); of userspace, 4.4 s is `dhcpcd.service` before
`network-online.target`, which belmont's daemon waits for. Both are `dev`'s configuration. The
rest of the 38 s from stop to answering is the stop: with nested virtualization a stop cannot save
(§H), so it is the guest's own shutdown followed by this cold boot, where a restore takes 1 to 2 s.

The disk climb: virtio-blk, `cached`, `full`, measured with check 66's jobs (medians of three
rounds, the Mac's own cell first in each round, then the guest before and after the change, the
change made live in the guest through sysfs; one harness run per round), the build of branch
`disk`, main's scratch image (built before the SSD rule: the rounds set `queue/rotational` and
`queue/scheduler` first), load average 2.6 to 4.0. Baseline (check 66 itself, so `mq-deadline`
and rotational): guest sequential write 6,918 MiB/s,
read 8,827 MiB/s, random 4k read 31,200 IOPS, fsync 177/s, fdatasync 330/s; Mac 2,775, 2,775,
11,953, 331.
1. Scheduler `mq-deadline` instead of `none` (both not rotational): write 5,565 → 7,420 (ranges
   5,446 to 6,826 and 6,095 to 7,529 overlap), read 1.03×, random 0.98×, fsync 157 → 152,
   fdatasync 332 → 331; dropped. R9.4's `none` stays.
2. Rotational 1 instead of 0 (scheduler `none`): new file 0.77×, write 0.74×, read 0.98×, random
   0.98×, fsync 174 → 153, fdatasync 331 → 331; dropped.
The climb stops after these two. What is left is the flush: fdatasync runs at the Mac's
`F_FULLFSYNC` rate in every run (factor 1.00), and fsync at half of it, so no queue or scheduler
setting moves it.

## J. The GPU spike (C2), 2026-12-02

A custom virtio-gpu (`crates/devices` `gpu`, `crates/vz` `gpu`) over libkrun's rutabaga_gfx and the
krunkit fork of virglrenderer (0.10.4d, Venus only), on the Mac's GPU through Mesa 26.2.6's
KosmicKrisp, in a 2 GiB scratch guest (Linux 7.3.1, Mesa 26.2.6). Debug build. Checks in
`checks/gpu`, run `673cb4`.

- **The host stack.** `vulkaninfo --summary`, headless: KosmicKrisp names `Apple M3 Pro`
  (`DRIVER_ID_MESA_KOSMICKRISP`, API 1.4.354, conformance 1.4.3.2); MoltenVK 1.4.2 names
  `Apple M3 Pro` (API 1.4.363). Both come from nixpkgs' binary cache; only virglrenderer is
  built, relinked from MoltenVK to the Vulkan loader (`nix/gpu-host.nix`).
- **Only the krunkit stack runs Venus on macOS.** Upstream virglrenderer 1.3.0 exports blobs only
  as file descriptors; the fork exports host-visible Vulkan memory as a host pointer
  (`virgl_renderer_resource_get_map_ptr`), which the device maps with
  `VZVirtioSharedMemoryRegion -mapMemory:atOffset:size:` (a host pointer, 16 KiB aligned). vtest
  carries no host pointer, so `virgl_test_server` cannot serve Venus on the Mac.
- **`mapMemory:` accepts KosmicKrisp's Metal-backed memory:** no map failed in any run.
- **16 KiB pages.** Linux 7.2 and later read the device's `blob_alignment`
  (`VIRTIO_GPU_F_BLOB_ALIGNMENT`), and Mesa 26 rounds blobs to it; the device offers 16 KiB.
  Linux 6.18 has neither, and would place 4 KiB blobs the Mac cannot map.
- **In the guest** `vulkaninfo --summary` names `Virtio-GPU Venus (Apple M3 Pro)`.
- **vkmark, offscreen (`--winsys headless`) at 3024×1964, frames per second:**

  | scene | Venus on KosmicKrisp | lavapipe (software, 9 vCPUs) |
  |---|---|---|
  | cube | 758 | 391 |
  | shading (phong) | 715 | 121 |
  | texture | 716 | 77 |
  | effect2d (edge) | 879 | 66 |

  At 1920×1080: cube 1633 and phong 1579 through Venus, cube 1209 on lavapipe. Again on the
  landed build (run `4f4350`, 3024×1964): Venus 925, 914, 948 and 755; lavapipe 418, 153, 85
  and 67.
- **MoltenVK through the Vulkan loader does not serve Venus** (run `827d8b`): the guest's Venus
  driver gets `VK_ERROR_INCOMPATIBLE_DRIVER` from `vkCreateInstance` and `vulkaninfo` lists only
  llvmpipe. MoltenVK is a portability driver, which the loader hides from an instance created
  without `VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR`; the krunkit fork links MoltenVK
  directly instead. The fallback is that build of the fork, not a loader setting; KosmicKrisp,
  conformant, needs neither.
- **A frame:** amber rendered a 1920×1080 gradient offscreen through Venus; the PNG matched.
- **The scanout:** the guest's 3024×1964 console, copied from its guest pages into host memory
  per flush, 2.3 ms mean and 5.5 ms longest per full frame (23.7 MB), and captured as a PNG.
- **Limits found.**
  - A machine with a custom device that does not support save and restore cannot be saved:
    `saveMachineStateToURL:` raises; `Machine::save` refuses it first.
  - The macOS renderer offers no dma-buf: Venus in the guest exposes neither
    `VK_KHR_external_memory_fd` nor `VK_EXT_external_memory_dma_buf`. So Vulkan WSI presents by
    CPU copies into shared memory, zink (GL over Vulkan) refuses to start ("KHR_external_memory_fd
    required"; `eglinfo` falls back to llvmpipe, run `9a9c3d`), and the GPU has no GL for niri or
    Firefox. niri refuses software EGL ("software EGL renderers are skipped") and needs that
    check removed to run at all, on this device or VZ's. GL on the GPU needs the renderer to
    export host-visible memory as guest dma-bufs and import them by host pointer
    (`VK_EXT_external_memory_host`, which KosmicKrisp has): a change to the fork.
  - VZ 27's custom device reports no writes to its configuration space, so virtio-input's
    `select`/`subsel` protocol cannot be served: input goes over vsock to uinput in the guest.

## K. The display and input (C5), 2026-12-02

Checks in `checks/display`, the display guest `nix/scratch-display.nix` (niri), the hypervisor
built with `--features vz/gpu`.

- **Input reaches the guest over vsock.** The window's keys and trackpad touches go to vsock port
  1025, where `hypervisor-agent input` replays them on a uinput keyboard and a uinput clickpad
  (`hypervisor touchpad`, 150×98 mm, clickfinger). Three fingers moving across it, sent through
  the port, reach libinput as `GESTURE_SWIPE_BEGIN` with 3 fingers, and a key as `KEY_A` (runs
  `f7d56d`, `2a71eb`, `2f6b38`).
- **niri on this GPU.** With no GL on the GPU (E§J) niri rejects llvmpipe ("software EGL
  renderers are skipped") and, once allowed, looks for llvmpipe's render node on the virtio-gpu
  render node (`NoDevice`); the display guest patches out the first and sets
  `debug { render-drm-device "/dev/dri/card0" }`. niri names the output from the device's EDID
  and takes its size from the window: 2560×1600, scale 1.75, on the 5K screen.
- **The window's size reaches the guest** as a virtio-gpu display event, and niri's mode follows.
- **macOS refuses a full-screen space to the hypervisor's window** (`windowDidFailToEnterFullScreen:`,
  run `97a435`; an earlier run entered it and left it within a second): the process is started
  without the user, so it is not the active app. A borderless window above the menu bar covers
  the screen instead, active or not; Control-Option-Command-Escape turns it into an ordinary
  window.
- **An EDID's detailed timing stops at 4095 pixels and 655.35 MHz.** For the 5K screen
  (5120×2880) the guest saw the timing, rejected it and had no mode, so niri disabled the output;
  the EDID now carries no timing for such a size and the guest takes the mode from the display
  information (with the physical size still from the EDID).
- **The whole path runs** (run of 03:13): niri composites with llvmpipe into the guest's 2D
  resources, vkcube renders through Venus into shared memory, and the window shows the frames:
  the scanout captured as a PNG shows niri's hotkey overlay over vkcube's cube.
  `70-R4.1` passes: the window covers the 5K screen at 5120×2880 and niri's output is
  5120×2880 at scale 2 (from the EDID's 599×340 mm).
- **R4.3, first measure (debug build):** during vkcube under niri on the 5K screen (60 Hz),
  29.3 frames presented per second (longest interval 83 ms), the guest flipping 28.5 times a
  second: the guest's pace, not the presenter's. Full-frame transfers of 5120×2880 from the
  guest's pages took 36 ms mean (43 ms longest) in the debug build; with damage, niri transfers
  less. Not met: 60 here, 120 on the built-in panel.
- **Display rounds** (one change each; vkcube under niri on the 5K screen, debug builds, the Mac
  shared with `dev` and other agents' guests):
  1. Presenting off the device's queue from staging textures, then from the guest's 2D resources
     kept in Metal buffers (no CPU copy on present): first frames at 29.3 presented per second,
     guest-paced; not measured apart.
  2. A transfer row's first guest page found by binary search instead of walking the scatter
     list from its start (O(rows × pages) per frame): 29.3 → 37.0 presented per second (37.6 in
     another 5 s window), longest interval 83 → 50 ms; transfers 14 to 16 ms mean per frame.
     Kept. The transfer from the guest's pages is still the device's largest cost.
  3. The same code at `opt-level` 2 (the installed app is a release build): transfers 5.2 to
     6.3 ms mean per frame (from 14 to 16), yet 30.8 to 32.2 presented per second at Mac load 10
     to 13: the rate is the guest's, whose niri composites 5120×2880 with llvmpipe on 9 vCPUs.
     R4.3 waits on GPU composition in the guest (E§J's dma-buf export), not on the device.
- **This Mac has two screens:** the built-in 3024×1964 panel (set to look like 1800×1169, so
  3600×2338 pixels, 120 Hz) and an external 5K (5120×2880, the main screen, 60 Hz). Display `i`
  goes on screen `i`. With `displays = 2` niri has two outputs, 5120×2880 and 3600×2338, one in
  each screen's window (`75-R4.5`, run of 03:52).

## L. Sound and the clipboard, measured 2026-12-02

A scratch guest under a copy of the hypervisor signed with a scratch certificate and its own
bundle identifier (`local.hypervisor.session-scratch`), run as a launchd agent in `gui/<uid>`,
with tccd's and the VM process's logs (`log stream`).

- **Whose permission.** tccd attributes the VM process's requests to the responsible process: the
  hypervisor when it is the launchd job's program (as the installed agent runs it), and
  `belmont-launcher` for anything started through `belmont exec`. A harness started by a shell
  script under launchd is attributed to `/bin/sh`, for which tccd denies prompting ("Platform
  binary prompting is 'Deny'").
- **When the microphone prompt comes.** At the machine's start, with or without an input stream,
  the VM process and coreaudiod only make preflight queries (Microphone, AudioCapture,
  ScreenCapture; all "not determined", no prompt). The prompt is requested at the guest's first
  capture: 190 ms after `arecord` started, coreaudiod asked for kTCCServiceMicrophone
  (`preflight=no`) and tccd logged `AUTHREQ_PROMPTING` for the app's bundle.
- **While the prompt waits, the guest's sound device stops answering.** The input stream's start
  (`PCM_START`, 0x104) was not answered; the guest's virtio-snd timed out (1 s, then 5 s when
  raised), `arecord` failed with ETIMEDOUT, and every later request (stop, release, and the output
  stream's) timed out until the guest restarted. A second machine with the prompt still unanswered
  made no new request and hung the same way. What capture gives once the prompt is answered was
  not measured (no answer was given).
- **The first output start is slow in the login session.** As a `gui/<uid>` agent, the first
  `PCM_START` of the output stream took 3.5 to 4.3 s (one second of silence played in 4,320 ms with
  the guest's timeout at 5 s, and failed with EIO at the default 1 s); later starts took under
  0.8 s. Started from `belmont exec` it took under 1 s. The guest module raises the timeout to
  10 s.
- **The guest's devices.** Card 0: playback on device 0, capture on device 1 (`hw:0,1`;
  `arecord` without `-D` opens device 0 and fails). Playback defaults: 48 kHz, period 6,000 frames
  (125 ms), buffer 24,000 (500 ms); the device also accepts a 480-frame buffer with 240-frame
  periods (10 ms, 5 ms), so the guest's own buffering need not dominate R6.3.
- **The hypervisor's own request comes at start.** With an input stream, tccd received the
  hypervisor's `TCCAccessRequest` for the microphone (`preflight=no`) at the machine's start,
  before any capture.
- **Latency cannot be measured digitally without a new permission.** Capturing the Mac's output
  needs System Audio Recording (kTCCServiceAudioCapture, a Core Audio process tap) or Screen
  Recording (ScreenCaptureKit); VZ's `VZHostAudioOutputStreamSink` exposes no samples. R6.3 is
  measured speaker to microphone in the morning.
- **The pasteboard needs the login session.** In launchd's System domain (`belmont exec`), `pbcopy`
  fails and `pbpaste` prints nothing; from a `gui/<uid>` agent both work.
- **AppKit asks before a process reads the general pasteboard** (27.0 SDK, `NSPasteboard.h`):
  "The default behavior for the General pasteboard is to ask upon programmatic access. All other
  pasteboards default to always allow access." After the first alert the app is listed in System
  Settings, where the owner can choose "always allow". `accessBehavior` (macOS 15.4) reads the
  setting without asking.
- **Data-control.** niri 26.04 (smithay) and sway 1.12 (wlroots 0.19) both offer
  `ext-data-control-v1`. A data-control client that sets the selection receives its own selection
  back as an event after its old source's `cancelled`, so the agent recognises its own selection.

## M. Data on the Mac, measured 2026-12-02

Scratch guests (2 GiB, 8 GiB disk) on the owner's Mac, checks 45 and 60–65, with the Mac under the
owner's guest and other agents' builds (load average about 20).

- **R1.9's repair lines were the ESP.** systemd's `gpt-auto` generator mounted the ESP at `/boot`
  and `systemd-boot-random-seed` wrote to it at every boot, so a `kill -9` left the FAT dirty bit
  and the next boot's `fsck.fat` printed "Dirty bit is set… Automatically removing dirty bit". The
  root printed only `root: recovering journal`. With the automount masked and the random seed not
  installed: `booted in 6.676 s; 2 fsck lines, 0 naming a repair`.
- **`kill -9` during writes** (check 60): 2,306 fsynced records acknowledged, 2,308 on disk, none
  out of sequence; 3,133,111 records without fsync acknowledged, 2,610,311 on disk (the last 5 s
  lost); journal replay only.
- **An unused save** (check 61), with the agent's `sync` before the save: 3,661,607 records without
  fsync acknowledged, 3,656,839 on disk; the sync took 0.1 s, the stop 4.9 s. Without the sync a
  stop at a moment of writes loses what a `kill -9` loses.
- **A full guest file system** (check 62): `echo: write error: No space left on device`; ssh logs
  in in 0.35 s and the state stays `running`; after deleting, writes succeed.
- **Flushes** (caching `automatic`, synchronization `full`): 4k writes with fsync each 136/s in the
  guest against 287 `F_FULLFSYNC`/s on the Mac; sequential write 892 MiB/s (256 MiB, direct). The
  modes are compared in §O.
- **Discard reaches the file** (check 64): virtio-blk shows discard granularity 512 B, maximum
  8 GiB; `du -k` of `disk.raw` 2,453,260 before, 3,436,300 after writing 1 GiB, 1,615,880 within
  0.03 s of `fstrim -v /` (6.3 GiB trimmed, the image's own unused blocks included).
- **Clones** (check 65): `cp -c` of `disk.raw` (1.6 GB used) 0.003 s, of a 200 GiB `mkfile -n`
  file 0.010 s; the guest restores from its save afterwards.
- **Time Machine and snapshots** (`tmutil`, read only): no destination configured, no local
  snapshots of `/`; `/tmp` excluded. Time Machine copies a changed file whole, and an excluded
  file still sits in the volume's local snapshots (eclecticlight.co, "Time Machine 15: Large
  files including VMs", 2020). The Mac's data volume had 68 GiB free.

## N. KVM inside a guest (nested virtualization), measured 2026-12-02

Check 68 on a scratch guest (9 vCPUs, 2 GiB) with `nested_virtualization = true` and the image
variant (since removed), holding the Mac lock (no other scratch guest; `dev` running
belmont's release gate, Mac load average 15 to 18). The inner VM: `-machine virt -accel
kvm -cpu host -smp 2 -m 512` (QEMU 11.1), the scratch guest's own kernel booted directly with a busybox
initrd, virtio-blk (`cache=none`) and a virtio console. Times in seconds, by the inner clock for the
jobs.

- **What the guest sees.** GICv3 (QEMU's `gic-version=2` is refused: "KVM does not support GICv2
  emulation"), the arch timer at 24 MHz, every CPU started at EL2, `kvm [1]: Hyp nVHE mode
  initialized successfully`, with 568 coarse and 664 fine-grained NV trap handlers.
  `VZGenericPlatformConfiguration` offers only `nestedVirtualizationSupported` and
  `nestedVirtualizationEnabled`.

| inner VM | to init (wall; inner uptime) | 80 kB to the serial port | 80 kB to virtio-console | 512 MiB sha256 | 500k 1-byte `dd` | 256 MiB write / read, direct |
|---|---|---|---|---|---|---|
| KVM | 5.14; 0.40 | 9.30 | 0.22 | 2.81 | 0.14 | 0.64 / 0.74 |
| KVM, `-smp 1` | 4.79; 0.56 | 8.54 | 0.17 | 2.27 | 0.13 | 0.76 / 0.79 |
| KVM, `-smp 4` | 4.53; 0.41 | 8.29 | 0.16 | 2.71 | 0.15 | 3.16 / 1.36 |
| KVM, transparent huge pages `always` | 4.55; 0.44 | 8.31 | 0.20 | 2.72 | 0.14 | 0.47 / 0.47 |
| KVM, hugetlbfs 2 MiB | 4.27; 0.39 | 8.28 | 0.20 | 2.52 | 0.14 | 1.06 / 0.33 |
| TCG | 3.18; 2.10 | 0.19 | 0.34 | 6.60 | 3.30 | 0.93 / 0.96 |
| KVM `-smp 4`, the guest's 9 CPUs busy (`stress-ng --cpu 0`) | 7.91; 1.35 | 11.81 | 1.04 | 18.50 | 0.23 | 4.14 / 3.51 |
| TCG `-smp 4`, the guest busy | 8.01; 5.48 | 0.62 | 5.41 | 70.43 | 5.90 | 4.37 / 4.60 |

- **Exits per KVM run** (the guest's `/sys/kernel/debug/kvm` totals, sampled while the inner VM
  ran): 349,223, of which 168,107 MMIO exits to QEMU (the serial job: two per character),
  11,543 WFI, 3,134 MMIO handled in the kernel, 67 HVC. Without the serial job: 175,802, of which
  1,363 to QEMU and 10,034 WFI. Huge pages change neither the count nor the times, so stage-2
  faults are not what costs. The rest of the exits are not classified: a `kvm_exit` histogram
  trigger in tracefs made the scratch guest reboot.
- **An exit to QEMU costs about 50 µs** (80 kB in 9.3 s for 168,000 exits), against about 1 µs
  per character under TCG. A NixOS test node forwards its journal at `debug` level to the serial
  port (`test-instrumentation.nix`: `ForwardToConsole`, `MaxLevelConsole = "debug"`,
  `boot.consoleLogLevel = 7`), so its boot is paced by this cost.
- **QEMU spends about 4 s before the inner kernel starts** under KVM (wall time to init less the
  inner uptime), 1 s under TCG.
- **The guest itself** with nested virtualization off and on, four runs (512 MiB `sha256sum`,
  1,000 forks, ssh round trip; 500k 1-byte `dd` 0.13 to 0.19 throughout): off 1.36 to 2.12,
  0.42 to 1.19, 0.094 to 0.163; on 1.36 to 2.65, 0.47 to 1.62, 0.098 to 0.198. On was slower by
  a quarter in the one run with the Mac at its busiest and equal or faster in the other three.
- **vfkit 0.6.3 `--nested`**, the same image and jobs (no serial job): 175,847 exits, init at
  4.60 s (inner 0.32), sha256 2.54 s, syscalls 0.14 s, TCG 6.40 s and 2.89 s: the same as under
  the hypervisor, so the cost is Apple's nested virtualization with Linux's nVHE KVM, not ours.

## O. The disk matrix, measured 2026-12-02

Scratch guests (2 GiB, 8 GiB disk) on the owner's Mac, holding the Mac lock, with `dev` running
(load average 5 to 9.5). fio 3.42 in the guest and on the Mac (`nixpkgs#fio`, built with
`fcntl(F_FULLFSYNC)` for its fsync), on the same APFS volume: direct I/O (`O_DIRECT` in the
guest, `F_NOCACHE` on the Mac), psync, queue depth 1, a 1 GiB file. Columns: a new file's
sequential write (after `fstrim`, so the Mac allocates too), sequential write and read in 1 MiB
blocks (MiB/s), random 4k read (IOPS), 4k writes with fsync each (/s). Each cell is the median of
three rounds; the rounds ran every cell in turn, the Mac's first. The factor is the guest's median
over the Mac's.

| cell | new | write | read | random 4k read | 4k write + fsync |
|---|---|---|---|---|---|
| Mac | 2,868 | 3,424 | 1,771 | 10,647 | 283 |
| virtio-blk, automatic, full | 729 | 298 (0.09) | 879 (0.50) | 9,833 (0.92) | 207 (0.73), two rounds |
| virtio-blk, automatic, fsync | 343 | 339 (0.10) | 984 (0.56) | 10,764 (1.01) | 12,460 (44) |
| virtio-blk, automatic, none | 2,102 | 839 (0.25) | 998 (0.56) | 8,311 (0.78) | 13,054 (46) |
| **virtio-blk, cached, full** | 2,797 | 3,531 (1.03) | 8,393 (4.74) | 41,340 (3.88) | 164 (0.58) |
| virtio-blk, cached, fsync | 3,737 | 3,953 (1.15) | 8,192 (4.63) | 31,075 (2.92) | 11,957 (42) |
| virtio-blk, cached, none | 7,366 | 7,585 (2.22) | 7,699 (4.35) | 32,836 (3.08) | 16,673 (59) |
| virtio-blk, uncached, full | 391 | 302 (0.09) | 872 (0.49) | 9,935 (0.93) | 197 (0.70) |
| virtio-blk, uncached, fsync | 309 | 345 (0.10) | 916 (0.52) | 9,366 (0.88) | 13,243 (47) |
| virtio-blk, uncached, none | 346 | 1,678 (0.49) | 1,085 (0.61) | 8,802 (0.83) | 12,035 (43) |
| NVMe, automatic, full | 340 | 301 (0.09) | 878 (0.50) | 9,247 (0.87) | 328 (1.16) |
| NVMe, automatic, fsync | 298 | 300 (0.09) | 913 (0.52) | 10,668 (1.00) | 14,008 (50) |
| NVMe, automatic, none | 294 | 295 (0.09) | 913 (0.52) | 10,039 (0.94) | 12,798 (45) |
| NVMe, cached, full | 3,160 | 4,591 (1.34) | 7,529 (4.25) | 31,333 (2.94) | 273 (0.96) |
| NVMe, cached, fsync | 4,530 | 4,551 (1.33) | 7,013 (3.96) | 32,761 (3.08) | 13,857 (49) |
| NVMe, cached, none | 6,564 | 8,126 (2.37) | 8,393 (4.74) | 34,342 (3.23) | 16,221 (57) |
| NVMe, uncached, full | 296 | 302 (0.09) | 801 (0.45) | 9,087 (0.85) | 324 (1.14) |
| NVMe, uncached, fsync | 298 | 296 (0.09) | 882 (0.50) | 11,009 (1.03) | 14,605 (52) |
| NVMe, uncached, none | 291 | 298 (0.09) | 947 (0.53) | 9,417 (0.88) | 14,486 (51) |

With the build that ships it (no seam, check 66, load 3.3, the image's disk still rotational
with `mq-deadline`), virtio-blk, `cached`, `full`
against the Mac: write 6,918 against 2,775 MiB/s (2.49), read 8,827 against 2,775 (3.18), random
4k read 31,200 against 11,953 IOPS (2.61), fsync 177 against 331/s (0.53), fdatasync 330/s
(1.00 of the Mac's `F_FULLFSYNC`). Six further runs gave fsync factors of 0.45, 0.47, 0.47, 0.53, 0.55 and 0.58; the 0.45 (144
against 323/s, load 6.6) fell just under check 66's bound and the run after it passed at 0.55.

The spread is wide, the Mac's own included (its write ranged from 531 to 4,266 MiB/s and its
fsync from 180 to 331/s over the three rounds); the guest's cells moved with it.

- **`fsync` and `none` drop flushes.** In every caching mode and on both devices they reach 9,000
  to 17,000 guest fsyncs/s, 40 to 60 times the Mac's full-sync rate: a flush there does not reach
  the SSD.
- **`automatic` behaves as `uncached`.** Without the Mac's page cache, a 1 MiB write takes 3.3 ms
  (300 MiB/s, a tenth of the Mac) and a 1 MiB read 1.1 ms; random 4k reads match the Mac. With
  `cached`, writes and the reads that follow them run from the Mac's memory.
- **A flush under `full`**: 4k overwrites of a written file in the guest, the Mac's rate
  measured right after each (perl, `F_FULLFSYNC` after each 4 KiB write), load 3 to 4.

| disk | fdatasync each (/s) | `O_DSYNC` each (/s) | random 4k read, queue depth 32 | Mac `F_FULLFSYNC` (/s) |
|---|---|---|---|---|
| virtio-blk, cached | 350 | 337 | 400,912 | 287 |
| virtio-blk, uncached | 585 | 597 | 69,629 | 324 |
| NVMe, cached | 331 | 31,726 | 85,958 | 328 |
| NVMe, uncached | 600 | 28,343 | 68,506 | 332 |

  A guest fdatasync (one flush) runs at the Mac's `F_FULLFSYNC` rate under `cached`. The guest's
  NVMe has a volatile write cache and FUA (`queue/fua` 1); Linux writes an `O_DSYNC` overwrite as
  one FUA write, which completes at 30,000/s, a hundred times the Mac's full-sync rate, so FUA is
  not durable there, and ext4 writes its journal's commit block with FUA. virtio-blk has no FUA
  (`queue/fua` 0): an `O_DSYNC` write is a write and a flush, and ext4's fsync is two flushes
  (164/s against fdatasync's 350/s). This is why NVMe's fsync rate is above the Mac's.
- **The Mac's sync calls** (perl, 4 KiB overwrites in a 1 MiB file, 5 s each, two runs):
  buffered write + `F_FULLFSYNC` 271 and 250/s; `F_NOCACHE` write + `F_FULLFSYNC` 297 and 138/s;
  `F_FULLFSYNC` alone with nothing written 695,325 and 246,506/s (APFS skips a clean file);
  `F_NOCACHE` write + `F_BARRIERFSYNC` 3,826 and 339/s.
- **The Mac's memory under `cached`** (`vm_stat`, `memory_pressure`, load 2.8): a 2 GiB guest
  write with direct I/O raised the Mac's file-backed memory from 1,816 to 3,583 MiB, reading it
  back to 3,604 MiB; free memory stayed at 45 to 46% and the pressure level at 2, since macOS
  counts file cache as available. Deleting the file and fstrim took it back to 1,597 MiB: a punched
  hole leaves the cache too.
- **The guests' queues.** virtio-blk: one queue, 256 requests, `max_sectors_kb` 4096, 254
  segments, read-ahead 8 MiB, discard up to 8 GiB in 512 B units. NVMe: eight queues, 127
  requests, read-ahead 128 KiB, discard up to 2 TiB.
- **Saved state across the change.** A save taken under virtio-blk `automatic` restores under
  `cached` (same boot ID); a save restores into NVMe never (the start boots cold).
- **Discard costs nothing measurable** (virtio-blk, cached; three runs each with the root
  remounted `nodiscard` and `discard`, load 4.3 to 4.6): removing 20,000 4 KiB files and `sync`
  0.09 to 0.10 s either way, removing 1 GiB and `sync` 0.02 to 0.03 s either way; with `discard`
  the image's `du` falls at once (80 MB, then 1 GiB), without it at the next fstrim (0.01 to
  0.04 s). On a 200 GiB root: fstrim 0.116 s first after boot, 0.053 s again, 0.063 s after
  deleting 1 GiB.
- **The I/O error under `uncached` and `none`.** Seen twice by an earlier run of the matrix (load
  about 20): `fio: io_u error on file /root/fio: Input/output error: write offset=986710016,
  buflen=1048576`, the device failing a 1 MiB write of a new file; once the guest stopped answering
  afterwards. Not seen in ten runs since (six on virtio-blk, four on NVMe, load 3.9 to 9.5), and
  neither the VM process's nor the kernel's unified log has a disk message for that hour. The
  device returns an error when the Mac's write fails, and a new file in the guest needs the Mac's
  free space; whether the volume was full then is not known. The mode is not used.
- **A custom virtio-blk is not built.** `cached` meets every target but fsync, and fsync stops at
  two full syncs per ext4 commit on any device without a durable FUA; a device of our own doing
  `pwrite` and `F_FULLFSYNC` would do the same two syncs.

## P. GPU composition, tried 2026-12-02 (branch `display`, not landed)

- **What works.** With upstream virglrenderer (main of 2026-12-01, Venus on macOS: shm imported
  as host memory, the Vulkan 1.4 protocol), a patch that advertises dma-bufs to the guest
  (`VK_EXT_external_memory_dma_buf`, `VK_EXT_queue_family_foreign`, the linear format modifier
  as linear tiling) and the render server's fences on its sync thread, zink runs on Venus on
  KosmicKrisp: `eglinfo -p gbm` names "zink Vulkan 1.4(Virtio-GPU Venus (Apple M3 Pro)
  (MESA_KOSMICKRISP))", GL 2.1 and GLES 2.0 (3.3 with `MESA_GL_VERSION_OVERRIDE`; KosmicKrisp has
  no transform feedback and no custom border colour, so Mesa's own fallback skips zink and
  `MESA_LOADER_DRIVER_OVERRIDE=zink` is needed). The krunkit fork cannot run zink at all: its
  protocol lacks `VK_KHR_maintenance5`.
- **What blocks.** KosmicKrisp gives linear images no colour-attachment feature, and a dma-buf
  shared with the scanout is linear: niri starts on zink and fails with
  `NoSupportedPlaneFormat`. Advertising linear render targets from the renderer makes
  KosmicKrisp create a 2D-array view of a linear texture, which Metal's validation rejects
  (`Linear texture: must be of type MTLTextureType2D`), aborting the hypervisor.
- **Routes forward.** (a) KosmicKrisp: 2D views of linear images and linear colour attachments,
  a small driver change upstream (Metal renders into linear textures). (b) The renderer shares
  optimal images as Metal heaps (`VK_EXT_external_memory_metal`) between contexts, and the device
  presents scanouts by blitting from the texture: a new export path through virglrenderer,
  rutabaga and the device, several days.

## Q. dev's crash of 2026-12-02 13:01, and stopping under launchd

From `dev`'s journal (boot -1), the Mac's `console.log` and `hypervisor.log` of `dev`, and the
Mac's unified log, read only.

- **The guest panicked; nothing stopped it.** 12:58:41 `dev` switched to its 1.0 system, and
  fstrim (first run, the guest module's new timer) discarded 58.9 GiB of `/pool` by 12:58:49. At
  13:01:17.059 the kernel logged `EXT4-fs error (device vda2): ext4_lookup:1789: inode #1333840:
  comm rustc: iget: checksum invalid` and the same for #1333838 (one inode-table block); 0.47 s
  later a NULL dereference in `__bpf_prog_put` from PID 1 (`Attempted to kill init`), a panic, and
  `Rebooting in 10 seconds` (`panic=10`). The journal ends there because a panic writes no
  shutdown. The hypervisor running it was da5cb77 (disk caching `automatic`, synchronization
  `full`, stock devices only).
- **The boot loop.** 43 boots, each: the initrd's `systemd-fsck` runs e2fsck in preen mode, which
  exits 4 at the first problem it may not fix alone, near 85 to 92% (pass 2, directories: pass 1
  is 0 to 70%, pass 2 to 90%); the unit fails, the initrd enters emergency mode,
  `boot.panic_on_fail` crashes the kernel, and the same check runs again on the unchanged disk.
  Each panic also stored a dump in the EFI variables through `efi_pstore` until the store was full
  (`pstore: backend (efi_pstore) writing error (-28)`; the framework logged `SetVariable` failing
  with `EFI_OUT_OF_RESOURCES`).
- **How it ended.** The old process kept the machine through every reboot. The Mac's activation
  at 13:04:17 replaced the app (copy to `Hypervisor.app.new`, `rm -rf`, rename) and the file (one
  rename); the running process logged both hardware changes `at restart` and kept running. At
  13:17:39 `launchctl bootout` of the job came from a shell of a Claude Code session in Ghostty;
  launchd logged `Service did not exit 60 seconds after SIGTERM. Sending SIGKILL.` at 13:18:39 (the
  plist asks `ExitTimeOut` 120). e2fsck from the Nix store ran on the Mac from 13:15 on attached images (unified log), the root's `Last checked` is 13:19:10,
  and the job was loaded again at 13:19:46; systemd-boot, the new entry's tries spent, booted the
  previous generation, with the same initrd.
- **launchd caps `ExitTimeOut` at 60 s** for an agent in `gui/<uid>`: agents loaded with 30, 59,
  120 and 300 print `exit timeout = 30, 59, 60, 60` (`launchctl print`). A stop must end within 60
  s of SIGTERM; da5cb77 waited up to 90 s for a power-off after an unmount without a deadline.
- **The stop request reaches a running guest.** The generic platform's ACPI tables give the guest
  a power button (`PNP0C0C`, `ACPI: button: Power Button [PWRB]`) signalled through a PL061 GPIO
  (`ARMH0061`); `requestStopWithError:` presses it, and systemd-logind's `HandlePowerKey` powers
  off. In the initrd, in emergency mode, or before userspace, nothing handles it. The agent has no
  shutdown request; its `unknown variant power` was the 1.0 hypervisor's battery message to the
  older agent of the generation systemd-boot fell back to.
- **Discard through the framework's virtio-blk** advertises granularity 512 B and 8 GiB per
  request, and has no setting in the 27.0 SDK. The block layer takes at most 4 GiB less a sector
  from `discard_max_bytes`; 0 refuses every discard.
- **Reproduced, and the disk was intact** (scratch guest, the hypervisor of 23:50 Dec 1 with
  caching `automatic`, synchronization `full`; the check, since removed, filled a 64 GiB root with known files and trimmed it under load). After two online resizes and
  before any discard, the guest logged `iget: checksum invalid` (inode #53553) and `Bad message`,
  and 8 store files it never writes read differently after a cache drop. The disk, attached to
  another guest with its journal replayed, passed `e2fsck -fn`, and the 8 files matched the image
  byte for byte: `automatic` handed the running guest wrong data. Under `cached`/`full` the same
  steps with a 52.2 GiB fstrim gave no mismatch and no ext4 error, in one run. The device reports
  `write_zeroes_unmap_max_bytes` 0, so the guest's write-zeroes write zeroes and deallocate nothing.
  Not run: `automatic` with and without the guest's discards, which would show whether discard is
  the trigger; discard stays refused.

