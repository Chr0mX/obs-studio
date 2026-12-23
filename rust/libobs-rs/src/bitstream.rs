//! Most significant bit first reader (`util/bitstream.h`).

use std::ffi::c_int;
use std::ptr;

/// Shared with C, so `pos` stays one byte wide: data after the first 256 bytes cannot
/// be reached.
#[repr(C)]
pub struct BitstreamReader {
    pos: u8,
    sub_pos: u8,
    buf: *mut u8,
    len: usize,
}

impl BitstreamReader {
    pub fn new(data: &mut [u8]) -> Self {
        Self {
            pos: 0,
            sub_pos: 0x80,
            buf: data.as_mut_ptr(),
            len: data.len(),
        }
    }

    /// Reads zeros after the end. Only the last 8 bits are returned.
    ///
    /// # Safety
    /// The buffer must be valid for its length.
    pub unsafe fn read_bits(&mut self, bits: c_int) -> u8 {
        let mut value = 0;
        for _ in 0..bits {
            value <<= 1;
            if usize::from(self.pos) < self.len {
                // SAFETY: the position was just checked.
                let byte = unsafe { *self.buf.add(self.pos.into()) };
                value |= u8::from(byte & self.sub_pos != 0);
                self.sub_pos >>= 1;
                if self.sub_pos == 0 {
                    self.sub_pos = 0x80;
                    self.pos = self.pos.wrapping_add(1);
                }
            }
        }
        value
    }
}

#[no_mangle]
pub unsafe extern "C" fn bitstream_reader_init(r: *mut BitstreamReader, data: *mut u8, len: usize) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        ptr::write(
            r,
            BitstreamReader {
                pos: 0,
                sub_pos: 0x80,
                buf: data,
                len,
            },
        )
    }
}

#[no_mangle]
pub unsafe extern "C" fn bitstream_reader_read_bits(r: *mut BitstreamReader, bits: c_int) -> u8 {
    // SAFETY: guaranteed by the caller.
    unsafe { (*r).read_bits(bits) }
}

#[no_mangle]
pub unsafe extern "C" fn bitstream_reader_r8(r: *mut BitstreamReader) -> u8 {
    // SAFETY: guaranteed by the caller.
    unsafe { (*r).read_bits(8) }
}

#[no_mangle]
pub unsafe extern "C" fn bitstream_reader_r16(r: *mut BitstreamReader) -> u16 {
    // SAFETY: guaranteed by the caller.
    let bytes = unsafe { [(*r).read_bits(8), (*r).read_bits(8)] };
    u16::from_be_bytes(bytes)
}
