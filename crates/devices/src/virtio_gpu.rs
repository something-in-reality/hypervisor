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
/// A `RESOURCE_FLUSH` with `FLAG_FENCE` is answered at the display's first refresh after the
/// device has copied its frame, one period of the display's mode at most: a driver that sends
/// its flip event on the answer follows the screen's refreshes. This device's own bit, the last
/// of the device-specific ones below the transport's (virtio 1.3 §6), which the guest module's
/// kernel patch accepts.
pub const F_FLUSH_REFRESH: u32 = 23;

/// The device-specific feature bits (virtio 1.3 §6: 0 to 23).
pub const DEVICE_FEATURES: u64 = (1 << 24) - 1;

/// Whether a driver that accepted `features` is the guest's kernel, not its firmware: Linux's
/// driver accepts device features (`F_VIRGL`, `F_EDID`, `F_RESOURCE_BLOB`, `F_CONTEXT_INIT`:
/// `0x53000001b`), the firmware's 2D driver none (`0x100000000`, `VERSION_1` alone; measured on
/// the Mac, 2026-12-13). A reset of the device by such a driver is the guest restarting, or
/// powering off: the kernel has handed the device back.
pub fn kernel(features: u64) -> bool {
    features & DEVICE_FEATURES != 0
}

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
pub const BLOB_MEM_HOST3D_GUEST: u32 = 3;
/// The cache mode's bits of a blob's map info.
pub const MAP_CACHE_MASK: u32 = 0x0f;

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
pub struct cursor_pos {
    pub scanout_id: u32,
    pub x: u32,
    pub y: u32,
    pub padding: u32,
}

/// `CMD_UPDATE_CURSOR` and `CMD_MOVE_CURSOR` after the header; a move uses `pos` alone.
#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct update_cursor {
    pub pos: cursor_pos,
    pub resource_id: u32,
    pub hot_x: u32,
    pub hot_y: u32,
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
pub struct resource_create_3d {
    pub resource_id: u32,
    pub target: u32,
    pub format: u32,
    pub bind: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub array_size: u32,
    pub last_level: u32,
    pub nr_samples: u32,
    pub flags: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct box_3d {
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub w: u32,
    pub h: u32,
    pub d: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct transfer_host_3d {
    pub b: box_3d,
    pub offset: u64,
    pub resource_id: u32,
    pub level: u32,
    pub stride: u32,
    pub layer_stride: u32,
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

/// The timing's blanking, in pixels and lines (CVT reduced blanking), and its sync offsets and
/// widths.
const HBLANK: u32 = 160;
const VBLANK: u32 = 40;
const HFRONT: u32 = 48;
const HSYNC: u32 = 32;
const VFRONT: u32 = 3;
const VSYNC: u32 = 5;

/// The DisplayID extension block's tag, and its detailed timing data block's (type I).
const DISPLAYID: u8 = 0x70;
const DISPLAYID_TIMING: u8 = 0x03;

/// An EDID 1.4 base block and a DisplayID extension for one mode of `pixels` at `refresh` Hz
/// on a panel of `millimetres`, named `name` (its first 13 bytes) with serial number `serial`.
/// The mode is DisplayID's detailed timing, which holds any size and pixel clock a Mac screen has
/// (an EDID detailed timing stops at 4095 pixels and 655.35 MHz). The serial number is in its
/// string descriptor, which a numeric serial of 0 would not stand for.
pub fn edid(
    pixels: (u32, u32),
    millimetres: (u32, u32),
    refresh: u32,
    name: &str,
    serial: u32,
) -> [u8; 256] {
    let mut e = [0u8; 256];
    e[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    // Manufacturer `HVZ` (5-bit letters), an ID neither the PNP registry nor the hwdb's list of
    // it assigns, so a compositor names no company; product 1, week 1 of 2026, EDID 1.4.
    let id = |c: u8| u16::from(c - b'A' + 1);
    let maker = id(b'H') << 10 | id(b'V') << 5 | id(b'Z');
    e[8..10].copy_from_slice(&maker.to_be_bytes());
    e[10] = 1;
    e[12..16].copy_from_slice(&serial.to_le_bytes());
    (e[16], e[17], e[18], e[19]) = (1, (2026 - 1990) as u8, 1, 4);
    // Digital input, 8 bits per colour; size in cm; gamma 2.2; sRGB.
    e[20] = 0xa0;
    e[21] = (millimetres.0 / 10).min(255) as u8;
    e[22] = (millimetres.1 / 10).min(255) as u8;
    e[23] = 120;
    e[24] = 0x04;
    // sRGB chromaticity.
    e[25..35].copy_from_slice(&[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54]);
    // No standard timings.
    e[38..54].fill(0x01);
    // The monitor name and serial number, after a dummy descriptor and before one.
    e[57] = 0x10;
    e[72..90].copy_from_slice(&descriptor(0xfc, name));
    e[90..108].copy_from_slice(&descriptor(0xff, &serial.to_string()));
    e[111] = 0x10;
    e[126] = 1;
    e[127] = checksum(&e[..127]);

    // The DisplayID 1.3 section: its header, one detailed timing, its checksum.
    let (w, h) = pixels;
    let clock = u64::from(w + HBLANK) * u64::from(h + VBLANK) * u64::from(refresh) / 10_000;
    let x = &mut e[128..];
    x[0] = DISPLAYID;
    x[1..5].copy_from_slice(&[0x13, 23, 0, 0]);
    x[5..8].copy_from_slice(&[DISPLAYID_TIMING, 0, 20]);
    let t = &mut x[8..28];
    // Each value is stored less one; the mode is preferred.
    t[0..3].copy_from_slice(&(clock as u32 - 1).to_le_bytes()[..3]);
    t[3] = 0x80;
    for (at, value) in [
        (4, w),
        (6, HBLANK),
        (8, HFRONT),
        (10, HSYNC),
        (12, h),
        (14, VBLANK),
        (16, VFRONT),
        (18, VSYNC),
    ] {
        t[at..at + 2].copy_from_slice(&(value as u16 - 1).to_le_bytes());
    }
    x[28] = checksum(&x[1..28]);
    x[127] = checksum(&x[..127]);
    e
}

/// A display descriptor of `tag` holding `text`: at most 13 bytes, ended by a line feed and
/// padded with spaces.
fn descriptor(tag: u8, text: &str) -> [u8; 18] {
    let mut d = [b' '; 18];
    d[..5].copy_from_slice(&[0, 0, 0, tag, 0]);
    let text = &text.as_bytes()[..text.len().min(13)];
    d[5..5 + text.len()].copy_from_slice(text);
    if text.len() < 13 {
        d[5 + text.len()] = b'\n';
    }
    d
}

/// The byte that makes `bytes` and itself sum to 0.
fn checksum(bytes: &[u8]) -> u8 {
    0u8.wrapping_sub(bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)))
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
        let e = edid((3024, 1964), (302, 196), 120, "dev 1", 1);
        let sum = |bytes: &[u8]| bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b));
        assert_eq!(
            (sum(&e[..128]), sum(&e[128..]), sum(&e[129..157])),
            (0, 0, 0)
        );
        assert_eq!((e[21], e[22], e[126], e[128]), (30, 19, 1, DISPLAYID));
        assert_eq!(&e[72..90], b"\0\0\0\xfc\0dev 1\n       ");
        assert_eq!(&e[90..108], b"\0\0\0\xff\x001\n           ");
        assert_eq!(&e[12..16], &[1, 0, 0, 0]);
        // `HVZ`: 8, 22, 26 in five bits each.
        assert_eq!(&e[8..10], &[0x22, 0xda]);
        // 3024 and 1964 less one, and the pixel clock: 3184 × 2004 × 120 Hz in 10 kHz units.
        let t = &e[136..156];
        assert_eq!(u16::from_le_bytes([t[4], t[5]]), 3023);
        assert_eq!(u16::from_le_bytes([t[12], t[13]]), 1963);
        assert_eq!(
            u32::from_le_bytes([t[0], t[1], t[2], 0]) + 1,
            3184 * 2004 * 120 / 10_000
        );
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
