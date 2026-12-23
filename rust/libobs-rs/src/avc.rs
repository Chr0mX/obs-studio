//! H.264 (`obs-avc.h`).

use crate::bitstream::BitstreamReader;
use crate::bytes;
use crate::mem::Buffer;
use crate::nal::{self, obs_nal_find_startcode};
use crate::packet::{self, EncoderPacket, Extracted, Importance, Part};
use std::ffi::c_int;

const SLICE: u8 = 1;
const SLICE_IDR: u8 = 5;
const SEI: u8 = 6;
const SPS: u8 = 7;
const PPS: u8 = 8;

fn unit_type(first: u8) -> u8 {
    first & 0x1F
}

fn importance(first: u8) -> Importance {
    Importance {
        keyframe: unit_type(first) == SLICE_IDR,
        priority: i32::from(first >> 5),
    }
}

fn is_keyframe(data: &[u8]) -> bool {
    nal::units(data)
        .map(|unit| unit_type(unit.header))
        .find(|kind| matches!(*kind, SLICE | SLICE_IDR))
        .is_some_and(|kind| kind == SLICE_IDR)
}

/// The three SPS fields that `avcC` repeats for the High profiles.
struct HighParams {
    chroma_format_idc: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
}

/// `sps` starts at the profile, after the NAL header.
fn high_params(sps: &[u8]) -> HighParams {
    let mut rbsp = Vec::with_capacity(sps.len());
    let mut rest = sps;
    while let Some(&byte) = rest.first() {
        if rest.starts_with(&[0, 0, 3]) {
            // The 3 is an emulation prevention byte.
            rbsp.extend([0, 0]);
            rest = &rest[3..];
        } else {
            rbsp.push(byte);
            rest = &rest[1..];
        }
    }

    let mut reader = BitstreamReader::new(&mut rbsp);
    // SAFETY: the reader points at `rbsp`, which outlives it.
    unsafe {
        reader.read_bits(24); // profile, constraint flags, level
        exp_golomb(&mut reader); // id
        let chroma_format_idc = exp_golomb(&mut reader);
        if chroma_format_idc == 3 {
            reader.read_bits(1); // separate_colour_plane_flag
        }
        HighParams {
            chroma_format_idc,
            bit_depth_luma_minus8: exp_golomb(&mut reader),
            bit_depth_chroma_minus8: exp_golomb(&mut reader),
        }
    }
}

/// # Safety
/// The reader's buffer must be valid.
unsafe fn exp_golomb(reader: &mut BitstreamReader) -> u8 {
    let mut zeros = 0;
    // SAFETY: guaranteed by the caller.
    while zeros < 32 && unsafe { reader.read_bits(1) } == 0 {
        zeros += 1;
    }
    // SAFETY: guaranteed by the caller.
    let suffix = unsafe { reader.read_bits(zeros) };
    suffix
        .wrapping_add(1u32.wrapping_shl(zeros as u32) as u8)
        .wrapping_sub(1)
}

/// Builds the `avcC` record (ISO/IEC 14496-15, 5.3.3.1.2) from Annex B headers.
fn decoder_configuration(data: &[u8]) -> Option<Buffer> {
    let (mut sps, mut pps) = (None, None);
    for unit in nal::units(data) {
        match unit_type(unit.header) {
            SPS => sps = Some(unit.payload),
            PPS => pps = Some(unit.payload),
            _ => {}
        }
    }
    let (sps, pps) = (sps.filter(|sps| sps.len() >= 4)?, pps?);

    let mut out = Buffer::expecting(sps.len() + pps.len() + 15);
    out.push(&[0x01, sps[1], sps[2], sps[3], 0xFF, 0xE1]);
    out.push(&(sps.len() as u16).to_be_bytes());
    out.push(sps);
    out.push(&[0x01]);
    out.push(&(pps.len() as u16).to_be_bytes());
    out.push(pps);
    if matches!(sps[1], 100 | 110 | 122 | 244) {
        let high = high_params(&sps[1..]);
        out.push(&[
            0xFC | high.chroma_format_idc,
            0xF8 | high.bit_depth_luma_minus8,
            0xF8 | high.bit_depth_chroma_minus8,
            0, // number of SPS extensions
        ]);
    }
    Some(out)
}

#[no_mangle]
pub unsafe extern "C" fn obs_avc_keyframe(data: *const u8, size: usize) -> bool {
    // SAFETY: guaranteed by the caller.
    is_keyframe(unsafe { bytes(data, size) })
}

#[no_mangle]
pub unsafe extern "C" fn obs_avc_find_startcode(p: *const u8, end: *const u8) -> *const u8 {
    // SAFETY: guaranteed by the caller.
    unsafe { obs_nal_find_startcode(p, end) }
}

#[no_mangle]
pub unsafe extern "C" fn obs_parse_avc_packet(avc_packet: *mut EncoderPacket, src: *const EncoderPacket) {
    // SAFETY: guaranteed by the caller.
    unsafe { packet::parse(avc_packet, src, importance) }
}

#[no_mangle]
pub unsafe extern "C" fn obs_parse_avc_packet_priority(packet: *const EncoderPacket) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { packet::priority(packet, importance) }
}

/// Returns 0 and leaves `header` alone if `data` holds no usable headers.
#[no_mangle]
pub unsafe extern "C" fn obs_parse_avc_header(header: *mut *mut u8, data: *const u8, size: usize) -> usize {
    // SAFETY: guaranteed by the caller.
    let data = unsafe { bytes(data, size) };
    if data.len() <= 6 {
        return 0;
    }
    let out = if data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]) {
        decoder_configuration(data)
    } else {
        let mut copy = Buffer::expecting(data.len());
        copy.push(data);
        Some(copy)
    };
    let Some(out) = out else { return 0 };
    let (start, size) = out.into_raw();
    // SAFETY: guaranteed by the caller.
    unsafe { *header = start };
    size
}

#[no_mangle]
pub unsafe extern "C" fn obs_extract_avc_headers(
    packet: *const u8,
    size: usize,
    new_packet_data: *mut *mut u8,
    new_packet_size: *mut usize,
    header_data: *mut *mut u8,
    header_size: *mut usize,
    sei_data: *mut *mut u8,
    sei_size: *mut usize,
) {
    let out = Extracted {
        packet: (new_packet_data, new_packet_size),
        header: (header_data, header_size),
        sei: (sei_data, sei_size),
    };
    // SAFETY: guaranteed by the caller.
    unsafe {
        packet::extract(bytes(packet, size), out, |first| match unit_type(first) {
            SPS | PPS => Part::Header,
            SEI => Part::Sei,
            _ => Part::Packet,
        })
    }
}
