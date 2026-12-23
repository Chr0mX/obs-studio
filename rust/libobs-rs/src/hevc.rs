//! HEVC (`obs-hevc.h`).

use crate::packet::{self, EncoderPacket, Extracted, Importance, Part};
use crate::{bytes, nal};
use std::ffi::c_int;

const RASL_R: u8 = 9;
const BLA_W_LP: u8 = 16;
const RSV_IRAP_VCL23: u8 = 23;
const VPS: u8 = 32;
const PPS: u8 = 34;
const SEI_PREFIX: u8 = 39;
const SEI_SUFFIX: u8 = 40;

fn unit_type(first: u8) -> u8 {
    (first & 0x7F) >> 1
}

fn importance(first: u8) -> Importance {
    let (keyframe, priority) = match unit_type(first) {
        // Random access points
        BLA_W_LP..=RSV_IRAP_VCL23 => (true, nal::PRIORITY_HIGHEST),
        // Pictures others refer to have odd types, mainly P-frames
        kind @ 0..=RASL_R if kind % 2 == 1 => (false, nal::PRIORITY_HIGH),
        _ => (false, nal::PRIORITY_DISPOSABLE),
    };
    Importance { keyframe, priority }
}

#[no_mangle]
pub unsafe extern "C" fn obs_hevc_keyframe(data: *const u8, size: usize) -> bool {
    // SAFETY: guaranteed by the caller.
    nal::units(unsafe { bytes(data, size) })
        .map(|unit| unit_type(unit.header))
        .find(|kind| *kind <= RSV_IRAP_VCL23)
        .is_some_and(|kind| kind >= BLA_W_LP)
}

#[no_mangle]
pub unsafe extern "C" fn obs_parse_hevc_packet(hevc_packet: *mut EncoderPacket, src: *const EncoderPacket) {
    // SAFETY: guaranteed by the caller.
    unsafe { packet::parse(hevc_packet, src, importance) }
}

#[no_mangle]
pub unsafe extern "C" fn obs_parse_hevc_packet_priority(packet: *const EncoderPacket) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { packet::priority(packet, importance) }
}

#[no_mangle]
pub unsafe extern "C" fn obs_extract_hevc_headers(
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
            VPS..=PPS => Part::Header,
            SEI_PREFIX | SEI_SUFFIX => Part::Sei,
            _ => Part::Packet,
        })
    }
}
