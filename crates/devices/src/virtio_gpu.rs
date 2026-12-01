//! The virtio-gpu wire format (virtio 1.3 §5.7, Linux `include/uapi/linux/virtio_gpu.h`).
#![allow(
    non_camel_case_types,
    reason = "the structures keep the header's names"
)]

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

pub const DEVICE_ID: u16 = 16;

pub const F_VIRGL: u32 = 0;
pub const F_EDID: u32 = 1;
pub const F_RESOURCE_UUID: u32 = 2;
pub const F_RESOURCE_BLOB: u32 = 3;
pub const F_CONTEXT_INIT: u32 = 4;
/// `config.blob_alignment` holds the alignment of blob sizes and mapping offsets (Linux 7.2).
pub const F_BLOB_ALIGNMENT: u32 = 5;

/// The shared memory region that holds mapped blob resources.
pub const SHM_ID_HOST_VISIBLE: u8 = 1;
pub const MAX_SCANOUTS: usize = 16;

pub const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
pub const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
pub const CMD_RESOURCE_UNREF: u32 = 0x0102;
pub const CMD_SET_SCANOUT: u32 = 0x0103;
pub const CMD_RESOURCE_FLUSH: u32 = 0x0104;
pub const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
pub const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
pub const CMD_RESOURCE_DETACH_BACKING: u32 = 0x0107;
pub const CMD_GET_CAPSET_INFO: u32 = 0x0108;
pub const CMD_GET_CAPSET: u32 = 0x0109;
pub const CMD_GET_EDID: u32 = 0x010a;
pub const CMD_RESOURCE_ASSIGN_UUID: u32 = 0x010b;
pub const CMD_RESOURCE_CREATE_BLOB: u32 = 0x010c;
pub const CMD_SET_SCANOUT_BLOB: u32 = 0x010d;
pub const CMD_CTX_CREATE: u32 = 0x0200;
pub const CMD_CTX_DESTROY: u32 = 0x0201;
pub const CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
pub const CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
pub const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
pub const CMD_TRANSFER_TO_HOST_3D: u32 = 0x0205;
pub const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x0206;
pub const CMD_SUBMIT_3D: u32 = 0x0207;
pub const CMD_RESOURCE_MAP_BLOB: u32 = 0x0208;
pub const CMD_RESOURCE_UNMAP_BLOB: u32 = 0x0209;
pub const CMD_UPDATE_CURSOR: u32 = 0x0300;
pub const CMD_MOVE_CURSOR: u32 = 0x0301;

pub const RESP_OK_NODATA: u32 = 0x1100;
pub const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
pub const RESP_OK_CAPSET_INFO: u32 = 0x1102;
pub const RESP_OK_CAPSET: u32 = 0x1103;
pub const RESP_OK_EDID: u32 = 0x1104;
pub const RESP_OK_MAP_INFO: u32 = 0x1106;
pub const RESP_ERR_UNSPEC: u32 = 0x1200;
pub const RESP_ERR_OUT_OF_MEMORY: u32 = 0x1201;
pub const RESP_ERR_INVALID_SCANOUT_ID: u32 = 0x1202;
pub const RESP_ERR_INVALID_RESOURCE_ID: u32 = 0x1203;
pub const RESP_ERR_INVALID_CONTEXT_ID: u32 = 0x1204;
pub const RESP_ERR_INVALID_PARAMETER: u32 = 0x1205;

/// `config.events_read`: the displays changed.
pub const EVENT_DISPLAY: u32 = 1 << 0;

pub const FLAG_FENCE: u32 = 1 << 0;
pub const FLAG_INFO_RING_IDX: u32 = 1 << 1;

pub const BLOB_MEM_GUEST: u32 = 1;

pub const FORMAT_B8G8R8A8_UNORM: u32 = 1;
pub const FORMAT_B8G8R8X8_UNORM: u32 = 2;
pub const FORMAT_A8R8G8B8_UNORM: u32 = 3;
pub const FORMAT_X8R8G8B8_UNORM: u32 = 4;
pub const FORMAT_R8G8B8A8_UNORM: u32 = 67;
pub const FORMAT_X8B8G8R8_UNORM: u32 = 68;
pub const FORMAT_A8B8G8R8_UNORM: u32 = 121;
pub const FORMAT_R8G8B8X8_UNORM: u32 = 134;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct ctrl_hdr {
    pub type_: u32,
    pub flags: u32,
    pub fence_id: u64,
    pub ctx_id: u32,
    pub ring_idx: u8,
    pub padding: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct display_one {
    pub r: rect,
    pub enabled: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resp_display_info {
    pub hdr: ctrl_hdr,
    pub pmodes: [display_one; MAX_SCANOUTS],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resource_create_2d {
    pub resource_id: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

/// The body of `RESOURCE_UNREF`, `RESOURCE_DETACH_BACKING`, `CTX_ATTACH_RESOURCE`,
/// `CTX_DETACH_RESOURCE`, `RESOURCE_ASSIGN_UUID` and `RESOURCE_UNMAP_BLOB`.
#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resource_id {
    pub resource_id: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct set_scanout {
    pub r: rect,
    pub scanout_id: u32,
    pub resource_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resource_flush {
    pub r: rect,
    pub resource_id: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct transfer_to_host_2d {
    pub r: rect,
    pub offset: u64,
    pub resource_id: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resource_attach_backing {
    pub resource_id: u32,
    pub nr_entries: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct mem_entry {
    pub addr: u64,
    pub length: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct get_capset_info {
    pub capset_index: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resp_capset_info {
    pub hdr: ctrl_hdr,
    pub capset_id: u32,
    pub capset_max_version: u32,
    pub capset_max_size: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct get_capset {
    pub capset_id: u32,
    pub capset_version: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct ctx_create {
    pub nlen: u32,
    pub context_init: u32,
    pub debug_name: [u8; 64],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct cmd_submit {
    pub size: u32,
    pub num_in_fences: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resource_create_blob {
    pub resource_id: u32,
    pub blob_mem: u32,
    pub blob_flags: u32,
    pub nr_entries: u32,
    pub blob_id: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resource_map_blob {
    pub resource_id: u32,
    pub padding: u32,
    pub offset: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resp_map_info {
    pub hdr: ctrl_hdr,
    pub map_info: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct set_scanout_blob {
    pub r: rect,
    pub scanout_id: u32,
    pub resource_id: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub padding: u32,
    pub strides: [u32; 4],
    pub offsets: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct get_edid {
    pub scanout: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct resp_edid {
    pub hdr: ctrl_hdr,
    pub size: u32,
    pub padding: u32,
    pub edid: [u8; 1024],
}

/// The detailed timing's blanking, in pixels and lines (CVT reduced blanking).
const HBLANK: u32 = 160;
const VBLANK: u32 = 40;

/// An EDID 1.4 base block for one mode of `pixels` at 60 Hz on a panel of `millimetres`.
pub fn edid(pixels: (u32, u32), millimetres: (u32, u32)) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    // Manufacturer `HYP` (5-bit letters), product 1, week 1 of 2026, EDID 1.4.
    let id = |c: u8| u16::from(c - b'A' + 1);
    let maker = id(b'H') << 10 | id(b'Y') << 5 | id(b'P');
    e[8..10].copy_from_slice(&maker.to_be_bytes());
    e[10] = 1;
    (e[16], e[17], e[18], e[19]) = (1, (2026 - 1990) as u8, 1, 4);
    // Digital input, 8 bits per colour; size in cm; gamma 2.2; sRGB, preferred timing first.
    e[20] = 0xa0;
    e[21] = (millimetres.0 / 10).min(255) as u8;
    e[22] = (millimetres.1 / 10).min(255) as u8;
    e[23] = 120;
    e[24] = 0x06;
    // sRGB chromaticity.
    e[25..35].copy_from_slice(&[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54]);
    // No standard timings.
    e[38..54].fill(0x01);
    // The detailed timing, with reduced blanking, when the mode fits one (4095 by 4095 pixels,
    // 655.35 MHz); otherwise the guest takes the mode from the display information.
    let (w, h) = pixels;
    let clock = u64::from(w + HBLANK) * u64::from(h + VBLANK) * 60 / 10_000;
    let (wmm, hmm) = (millimetres.0.min(4095), millimetres.1.min(4095));
    if w > 4095 || h > 4095 || clock > 0xffff {
        e[24] = 0x04;
        e[57] = 0x10;
    } else {
        detailed(&mut e[54..72], (w, h), clock as u32, (wmm, hmm));
    }
    // The monitor name.
    e[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
    e[77..90].copy_from_slice(b"Mac display\n ");
    // Two dummy descriptors.
    e[93] = 0x10;
    e[111] = 0x10;
    e[127] = 0u8.wrapping_sub(e[..127].iter().fold(0u8, |sum, b| sum.wrapping_add(*b)));
    e
}

/// Writes a detailed timing descriptor for `w` by `h` pixels at `clock` (10 kHz units), with the
/// blanking `edid` uses, on a panel of `wmm` by `hmm` millimetres.
fn detailed(d: &mut [u8], (w, h): (u32, u32), clock: u32, (wmm, hmm): (u32, u32)) {
    let (hblank, hfront, hsync) = (HBLANK, 48u32, 32u32);
    let (vblank, vfront, vsync) = (VBLANK, 3u32, 5u32);
    d[0..2].copy_from_slice(&(clock as u16).to_le_bytes());
    d[2] = w as u8;
    d[3] = hblank as u8;
    d[4] = ((w >> 8) << 4 | hblank >> 8) as u8;
    d[5] = h as u8;
    d[6] = vblank as u8;
    d[7] = ((h >> 8) << 4 | vblank >> 8) as u8;
    d[8] = hfront as u8;
    d[9] = hsync as u8;
    d[10] = ((vfront & 0xf) << 4 | (vsync & 0xf)) as u8;
    d[11] = ((hfront >> 8) << 6 | (hsync >> 8) << 4 | (vfront >> 4) << 2 | vsync >> 4) as u8;
    d[12] = wmm as u8;
    d[13] = hmm as u8;
    d[14] = ((wmm >> 8) << 4 | hmm >> 8) as u8;
    d[17] = 0x1e;
}

/// `struct virtio_gpu_config`, the device's configuration space.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct config {
    pub events_read: u32,
    pub events_clear: u32,
    pub num_scanouts: u32,
    pub num_capsets: u32,
    pub blob_alignment: u32,
}

/// Reads a `T` from the front of `bytes`, returning it and the rest.
pub fn split<T: FromBytes>(bytes: &[u8]) -> Option<(T, &[u8])> {
    T::read_from_prefix(bytes).ok()
}

/// The response header for `type_` answering `request`: the fence and ring copied from it.
pub fn reply(type_: u32, request: &ctrl_hdr) -> ctrl_hdr {
    ctrl_hdr {
        type_,
        flags: request.flags & (FLAG_FENCE | FLAG_INFO_RING_IDX),
        fence_id: request.fence_id,
        ctx_id: request.ctx_id,
        ring_idx: request.ring_idx,
        padding: [0; 3],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_header() {
        assert_eq!(size_of::<ctrl_hdr>(), 24);
        assert_eq!(size_of::<resp_display_info>(), 24 + 16 * 24);
        assert_eq!(size_of::<ctx_create>(), 72);
        assert_eq!(size_of::<resource_create_blob>(), 32);
        assert_eq!(size_of::<set_scanout_blob>(), 72);
        assert_eq!(size_of::<resp_capset_info>(), 40);
        assert_eq!(size_of::<config>(), 20);
    }

    #[test]
    fn edid_checks_out() {
        let e = edid((3024, 1964), (302, 196));
        assert_eq!(e.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)), 0);
        assert_eq!((e[21], e[22]), (30, 19));
        // 3024 = 0xbd0 and 1964 = 0x7ac in the detailed timing.
        assert_eq!(
            (e[56], e[58] >> 4, e[59], e[61] >> 4),
            (0xd0, 0xb, 0xac, 0x7)
        );
    }

    #[test]
    fn edid_leaves_out_a_timing_too_large() {
        let e = edid((5120, 2880), (599, 340));
        assert_eq!(e.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)), 0);
        assert_eq!((e[54], e[55], e[57]), (0, 0, 0x10));
    }

    #[test]
    fn split_reads_the_header_and_leaves_the_body() {
        let hdr = ctrl_hdr {
            type_: CMD_RESOURCE_UNREF,
            fence_id: 7,
            ..Default::default()
        };
        let mut bytes = hdr.as_bytes().to_vec();
        bytes.extend_from_slice(
            resource_id {
                resource_id: 3,
                padding: 0,
            }
            .as_bytes(),
        );
        let (read, rest) = split::<ctrl_hdr>(&bytes).unwrap();
        assert_eq!((read.type_, read.fence_id), (CMD_RESOURCE_UNREF, 7));
        let (body, rest) = split::<resource_id>(rest).unwrap();
        assert_eq!((body.resource_id, rest.len()), (3, 0));
    }
}
