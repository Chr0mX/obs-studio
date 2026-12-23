//! AV1 (`obs-av1.h`).
//!
//! Unlike the C version, an OBU that claims to be longer than the packet is cut off at
//! the packet's end instead of being read past it.

use crate::mem::Buffer;
use crate::{bytes, packet};

const SEQUENCE_HEADER: u8 = 1;
const FRAME_HEADER: u8 = 3;
const METADATA: u8 = 5;
const FRAME: u8 = 6;
const METADATA_TYPE_ITUT_T35: u8 = 4;

struct Obu<'a> {
    kind: u8,
    whole: &'a [u8],
    payload: &'a [u8],
}

/// Splits a packet into OBUs.
fn obus(mut data: &[u8]) -> impl Iterator<Item = Obu<'_>> {
    std::iter::from_fn(move || {
        let first = *data.first()?;
        let has_extension = first & 0x04 != 0;
        let has_size = first & 0x02 != 0;

        let header = (1 + usize::from(has_extension)).min(data.len());
        let (header, size) = if has_size {
            let (size, length) = leb128(&data[header..]);
            (header + length, usize::try_from(size).unwrap_or(usize::MAX))
        } else {
            (header, usize::MAX)
        };
        let (whole, rest) = data.split_at(header.saturating_add(size).min(data.len()));
        data = rest;
        Some(Obu {
            kind: (first >> 3) & 0x0F,
            whole,
            payload: &whole[header..],
        })
    })
}

/// The value and the number of bytes it takes.
fn leb128(data: &[u8]) -> (u64, usize) {
    let mut value = 0;
    let mut length = 0;
    for &byte in data.iter().take(8) {
        value |= u64::from(byte & 0x7F) << (length * 7);
        length += 1;
        if byte & 0x80 == 0 {
            break;
        }
    }
    (value, length)
}

fn push_leb128(out: &mut Buffer, mut value: usize) {
    while value > 0x7F {
        out.push(&[value as u8 | 0x80]);
        value >>= 7;
    }
    out.push(&[value as u8]);
}

#[no_mangle]
pub unsafe extern "C" fn obs_av1_keyframe(data: *const u8, size: usize) -> bool {
    // SAFETY: guaranteed by the caller.
    obus(unsafe { bytes(data, size) })
        .filter(|obu| matches!(obu.kind, FRAME | FRAME_HEADER))
        .find_map(|obu| obu.payload.first())
        // show_existing_frame, then a two-bit frame_type where 0 is a key frame
        .is_some_and(|first| first & 0xE0 == 0)
}

#[no_mangle]
pub unsafe extern "C" fn obs_extract_av1_headers(
    packet: *const u8,
    size: usize,
    new_packet_data: *mut *mut u8,
    new_packet_size: *mut usize,
    header_data: *mut *mut u8,
    header_size: *mut usize,
) {
    // SAFETY: guaranteed by the caller.
    let data = unsafe { bytes(packet, size) };
    let mut new_packet = Buffer::expecting(data.len());
    let mut header = Buffer::expecting(0);
    for obu in obus(data) {
        if matches!(obu.kind, METADATA | SEQUENCE_HEADER) {
            header.push(obu.whole);
        }
        new_packet.push(obu.whole);
    }
    // SAFETY: guaranteed by the caller.
    unsafe {
        packet::write(new_packet, (new_packet_data, new_packet_size));
        packet::write(header, (header_data, header_size));
    }
}

#[no_mangle]
pub unsafe extern "C" fn metadata_obu_itu_t35(
    itut_t35_buffer: *const u8,
    itut_bufsize: usize,
    out_buffer: *mut *mut u8,
    outbuf_size: *mut usize,
) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        metadata_obu(
            itut_t35_buffer,
            itut_bufsize,
            out_buffer,
            outbuf_size,
            METADATA_TYPE_ITUT_T35,
        )
    }
}

/// Wraps a metadata payload in an OBU (AV1 specification, 5.3 and 5.8).
#[no_mangle]
pub unsafe extern "C" fn metadata_obu(
    source_buffer: *const u8,
    source_bufsize: usize,
    out_buffer: *mut *mut u8,
    outbuf_size: *mut usize,
    metadata_type: u8,
) {
    // SAFETY: guaranteed by the caller.
    let payload = unsafe { bytes(source_buffer, source_bufsize) };
    let mut out = Buffer::expecting(payload.len() + 13);
    out.push(&[METADATA << 3 | 0x02]); // has a size field
    push_leb128(&mut out, payload.len() + 2);
    out.push(&[metadata_type]);
    out.push(payload);
    out.push(&[0x80]); // trailing bits
                       // SAFETY: guaranteed by the caller.
    unsafe { packet::write(out, (out_buffer, outbuf_size)) };
}
