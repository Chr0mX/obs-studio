//! CRC-32 as used by zlib and Ethernet (`util/crc32.h`).

use crate::bytes;
use std::ffi::c_void;

const TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

#[no_mangle]
pub unsafe extern "C" fn calc_crc32(crc: u32, buf: *const c_void, size: usize) -> u32 {
    // SAFETY: guaranteed by the caller.
    let data = unsafe { bytes(buf.cast(), size) };
    !data.iter().fold(!crc, |crc, &byte| {
        TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8)
    })
}
