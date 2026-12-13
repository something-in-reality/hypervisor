//! Generators of configurations, Macs and peers for the property tests.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;

use crate::config::{Bytes, Config, Forward, GIB, Host, Share, Sound, Usb};
use crate::memory::Peer;

/// A valid guest name.
pub fn name() -> impl Strategy<Value = String> {
    "[a-z0-9-]{1,8}"
}

/// One of a few absolute paths, so that two draws are often equal.
fn path() -> impl Strategy<Value = PathBuf> {
    prop::sample::select(&["/a", "/b", "/Users/dyl/code", "/Users/dyl/my files"][..])
        .prop_map(PathBuf::from)
}

fn forward() -> impl Strategy<Value = Forward> {
    (1u32..4, 8080u16..8083).prop_map(|(guest, port)| Forward {
        guest,
        listen: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
    })
}

/// A size of whole GiB up to `gib`.
fn size(gib: u64) -> impl Strategy<Value = Bytes> {
    (1..=gib).prop_map(|gib| Bytes(gib * GIB))
}

/// A configuration that `Config::parse` accepts, under `name`, in `/h/<name>`.
pub fn config_named(name: impl Strategy<Value = String>) -> impl Strategy<Value = Config> {
    let machine = (
        name,
        option::of(size(256)),
        option::of(size(32)),
        any::<(bool, bool, bool, bool, bool)>(),
    );
    let lists = (
        vec((path(), any::<bool>()), 0..3),
        vec(forward(), 0..3),
        vec((path(), any::<bool>()), 0..3),
        proptest::collection::btree_map("[a-z./]{1,4}", "[a-z =,]{0,4}", 0..3),
    );
    (machine, lists).prop_map(|(machine, (shares, forwards, usb, labels))| {
        let (name, disk_size, memory, flags) = machine;
        let (output, input, home, nested_virtualization, rosetta) = flags;
        Config {
            directory: PathBuf::from("/h").join(&name),
            name,
            disk_size,
            memory,
            sound: Sound { output, input },
            home,
            nested_virtualization,
            rosetta,
            shares: shares
                .into_iter()
                .map(|(path, read_only)| Share { path, read_only })
                .collect(),
            forwards,
            usb: usb
                .into_iter()
                .map(|(image, read_only)| Usb { image, read_only })
                .collect(),
            labels,
        }
    })
}

/// A configuration that `Config::parse` accepts.
pub fn config() -> impl Strategy<Value = Config> {
    config_named(name())
}

/// A Mac of 1 to 16 cores and 4 to 64 GiB, whose largest machine is at most its memory.
pub fn host() -> impl Strategy<Value = Host> {
    (1usize..=16, 4u64..=64, 0u64..=4, any::<(bool, bool)>()).prop_map(
        |(cpus, memory, less, (nested_virtualization, rosetta))| Host {
            cpus,
            memory: memory * GIB,
            maximum_guest_memory: (memory - less) * GIB,
            nested_virtualization,
            rosetta,
        },
    )
}

/// Up to three running guests, each at a limit of 0 to 24 GiB.
pub fn peers() -> impl Strategy<Value = Vec<Peer>> {
    vec((name(), 0u64..=24), 0..3).prop_map(|peers| {
        peers
            .into_iter()
            .map(|(name, memory)| Peer {
                name,
                memory: memory * GIB,
            })
            .collect()
    })
}
