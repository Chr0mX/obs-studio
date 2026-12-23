//! `struct encoder_packet` from `obs-encoder.h`, and what H.264 and HEVC do with it.

use crate::mem::Buffer;
use crate::{bytes, nal};
use std::ffi::{c_int, c_long, c_void};

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EncoderPacket {
    pub data: *mut u8,
    pub size: usize,
    pub pts: i64,
    pub dts: i64,
    pub timebase_num: i32,
    pub timebase_den: i32,
    pub kind: c_int,
    pub keyframe: bool,
    pub dts_usec: i64,
    pub sys_dts_usec: i64,
    pub priority: c_int,
    pub drop_priority: c_int,
    pub track_idx: usize,
    pub encoder: *mut c_void,
}

/// What the first payload byte says about a NAL unit.
pub struct Importance {
    pub keyframe: bool,
    pub priority: i32,
}

/// Rewrites an Annex B packet with length prefixes, in a reference-counted buffer that
/// `obs_encoder_packet_release` frees.
///
/// # Safety
/// `src` must be a valid packet and `dst` valid for writing. They may be the same.
pub unsafe fn parse(dst: *mut EncoderPacket, src: *const EncoderPacket, importance: fn(u8) -> Importance) {
    // SAFETY: guaranteed by the caller.
    let mut packet = unsafe { *src };
    // SAFETY: a packet's data is valid for its size.
    let data = unsafe { bytes(packet.data, packet.size) };

    let references: c_long = 1;
    let mut out = Buffer::expecting(size_of::<c_long>() + data.len() + 64);
    out.push(&references.to_ne_bytes());
    for unit in nal::units(data) {
        let Importance { keyframe, priority } = importance(unit.header);
        packet.keyframe |= keyframe;
        packet.priority = packet.priority.max(priority);
        out.push(&(unit.payload.len() as u32).to_be_bytes());
        out.push(unit.payload);
    }

    let (start, size) = out.into_raw();
    // SAFETY: the reference count was written first, so the buffer is at least that long.
    packet.data = unsafe { start.add(size_of::<c_long>()) };
    packet.size = size - size_of::<c_long>();
    packet.drop_priority = packet.priority;
    // SAFETY: guaranteed by the caller.
    unsafe { *dst = packet };
}

/// # Safety
/// `packet` must be a valid packet.
pub unsafe fn priority(packet: *const EncoderPacket, importance: fn(u8) -> Importance) -> c_int {
    // SAFETY: guaranteed by the caller.
    let packet = unsafe { &*packet };
    // SAFETY: a packet's data is valid for its size.
    let data = unsafe { bytes(packet.data, packet.size) };
    nal::units(data)
        .map(|unit| importance(unit.header).priority)
        .fold(packet.priority, i32::max)
}

/// Where a NAL unit goes when headers are separated from picture data.
pub enum Part {
    Packet,
    Header,
    Sei,
}

/// The out-parameters of `obs_extract_*_headers`.
pub struct Extracted {
    pub packet: (*mut *mut u8, *mut usize),
    pub header: (*mut *mut u8, *mut usize),
    pub sei: (*mut *mut u8, *mut usize),
}

/// # Safety
/// All pointers in `out` must be valid for writing.
pub unsafe fn extract(data: &[u8], out: Extracted, part: fn(u8) -> Part) {
    let mut packet = Buffer::expecting(data.len());
    let mut header = Buffer::expecting(0);
    let mut sei = Buffer::expecting(0);
    for unit in nal::units(data) {
        match part(unit.header) {
            Part::Packet => packet.push(unit.with_start_code),
            Part::Header => header.push(unit.with_start_code),
            Part::Sei => sei.push(unit.with_start_code),
        }
    }
    for (buffer, target) in [(packet, out.packet), (header, out.header), (sei, out.sei)] {
        // SAFETY: guaranteed by the caller.
        unsafe { write(buffer, target) };
    }
}

/// # Safety
/// Both pointers must be valid for writing.
pub unsafe fn write(buffer: Buffer, (data, size): (*mut *mut u8, *mut usize)) {
    let raw = buffer.into_raw();
    // SAFETY: guaranteed by the caller.
    unsafe {
        *data = raw.0;
        *size = raw.1;
    }
}
