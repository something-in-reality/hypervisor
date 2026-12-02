# hypervisor

Linux guests on the owner's Mac (M3 Pro, macOS 27) through Virtualization.framework (VZ), in Rust.
One TOML file and one process per guest. README.md is the user's view; behaviour is documented in
rustdoc. BELMONT.md is the interface belmont, which runs the owner's guests, builds against.

## Layout

| Crate | What | Builds on |
|---|---|---|
| `core` | Configuration (`Config`, `Hardware`, the derivations), `plan` (live / at restart / refused), the agent `protocol`, `clipboard`'s connection, `input` mapping, `memory::effective` | Linux and Mac |
| `vz` | Everything that touches macOS: `Machine` over objc2-virtualization, the pasteboard, IOKit power, notifications, display windows and the custom GPU device (feature `gpu`) | Mac |
| `hypervisor` | The binary: `run` (one loop: signals, the machine's stop, a 2 s tick), `plan`, `console`, `connect`; control socket, home mount, forwards | Mac (its modules but `run` test on Linux) |
| `agent` | The guest side: memory figures, sync, clock, battery, notifications, uinput devices, the session clipboard | Linux |
| `devices` | The virtio-gpu device's state machine over rutabaga | Linux and Mac |

`nix/`: `app.nix` (Hypervisor.app, `hypervisor-install`), `guest.nix` (the NixOS guest module),
`scratch.nix` (a scratch guest image), `workspace.nix` (crane).

## Invariants

- Unsafe code only in `vz`, each site with `#[expect(unsafe_code, reason = …)]`.
- Every build is signed with a self-signed identity the owner holds, without hardened runtime, with
  the one entitlement `com.apple.security.virtualization`, so the designated requirement is
  `identifier "local.hypervisor" and certificate root = H"…"` and permissions survive releases.
  Scratch builds use bundle identifier `local.hypervisor.scratch` and their own identity.
- Derived, never configured: cpus (the Mac's less two), MAC `02` + sha256(name)[0..5], virtiofs
  tags sha256(path)[0..36], memory default (the Mac's less 2 GiB).
- Host↔guest is virtio-vsock only, dialled by the hypervisor: 22 sshd, 1024 agent, 1025 input,
  1026 session clipboard, 445 the home over SMB; `[[forward]]` reaches any other port.
- Stop (SIGTERM) ends within 50 s, because launchd caps `ExitTimeOut` at 60 s (the agent sets 60;
  without the key launchd allows 5 s) and then sends SIGKILL: the home is unmounted; if the file's hardware matches the running machine and there is
  no nested virtualization, the guest is synced and its state saved (restored once, only if the
  hardware record and the disk's inode, size and mtime match); otherwise the power button is
  pressed and a guest that has not powered off by 45 s is stopped by force, logged `FORCED STOP`.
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
