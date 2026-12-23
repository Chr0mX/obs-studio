//! Conversion between UTF-8 and `wchar_t` (`util/utf8.h`).
//!
//! An input size of 0 means that the string ends at its terminator. Without an output
//! buffer, the functions return the size it would need. They return 0 on errors.

#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
mod windows {
    use crate::bytes;
    use std::ffi::{c_char, c_int, CStr};
    use std::ptr;

    const CP_UTF8: u32 = 65001;

    #[link(name = "kernel32")]
    extern "system" {
        fn MultiByteToWideChar(page: u32, flags: u32, s: *const u8, len: c_int, out: *mut u16, size: c_int) -> c_int;
        fn WideCharToMultiByte(
            page: u32,
            flags: u32,
            s: *const u16,
            len: c_int,
            out: *mut c_char,
            size: c_int,
            default: *const c_char,
            used_default: *mut c_int,
        ) -> c_int;
    }

    #[no_mangle]
    pub unsafe extern "C" fn utf8_to_wchar(
        input: *const c_char,
        insize: usize,
        out: *mut u16,
        outsize: usize,
        _flags: c_int,
    ) -> usize {
        if input.is_null() {
            return 0;
        }
        // SAFETY: guaranteed by the caller.
        let text = unsafe {
            match insize {
                0 => CStr::from_ptr(input).to_bytes(),
                size => bytes(input.cast(), size),
            }
        };
        let text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text);
        // SAFETY: the input is a valid slice, and the caller guarantees the output.
        let written =
            unsafe { MultiByteToWideChar(CP_UTF8, 0, text.as_ptr(), text.len() as c_int, out, outsize as c_int) };
        written.max(0) as usize
    }

    #[no_mangle]
    pub unsafe extern "C" fn wchar_to_utf8(
        input: *const u16,
        insize: usize,
        out: *mut c_char,
        outsize: usize,
        _flags: c_int,
    ) -> usize {
        if input.is_null() {
            return 0;
        }
        let length = match insize {
            // SAFETY: the caller guarantees a terminator when the size is 0.
            0 => (0..).take_while(|&i| unsafe { *input.add(i) } != 0).count(),
            size => size,
        };
        // SAFETY: guaranteed by the caller.
        let written = unsafe {
            WideCharToMultiByte(
                CP_UTF8,
                0,
                input,
                length as c_int,
                out,
                outsize as c_int,
                ptr::null(),
                ptr::null_mut(),
            )
        };
        written.max(0) as usize
    }
}

#[cfg(not(windows))]
pub use portable::*;

#[cfg(not(windows))]
mod portable {
    use crate::bytes;
    use std::ffi::{c_char, c_int, CStr};

    const IGNORE_ERROR: c_int = 0x01;
    const SKIP_BOM: c_int = 0x02;
    const BOM: u32 = 0xFEFF;

    fn is_surrogate(character: u32) -> bool {
        (0xD800..=0xDFFF).contains(&character)
    }

    /// Decodes the sequence at the start of `text`, which may use the obsolete five and
    /// six byte forms. Returns the character and its length.
    fn decode(text: &[u8]) -> Option<(u32, usize)> {
        let first = text[0];
        let (length, high) = match first {
            0x00..=0x7F => (1, first),
            0xC0..=0xDF => (2, first & 0x1F),
            0xE0..=0xEF => (3, first & 0x0F),
            0xF0..=0xF7 => (4, first & 0x07),
            0xF8..=0xFB => (5, first & 0x03),
            0xFC..=0xFD => (6, first & 0x01),
            _ => return None,
        };
        text.get(1..length)?
            .iter()
            .try_fold(u32::from(high), |value, &byte| {
                (byte & 0xC0 == 0x80).then_some(value << 6 | u32::from(byte & 0x3F))
            })
            .map(|value| (value, length))
    }

    #[no_mangle]
    pub unsafe extern "C" fn utf8_to_wchar(
        input: *const c_char,
        insize: usize,
        out: *mut u32,
        outsize: usize,
        flags: c_int,
    ) -> usize {
        if input.is_null() || (outsize == 0 && !out.is_null()) {
            return 0;
        }
        // SAFETY: guaranteed by the caller.
        let mut text = unsafe {
            match insize {
                0 => CStr::from_ptr(input).to_bytes(),
                size => bytes(input.cast(), size),
            }
        };
        let ignore_errors = flags & IGNORE_ERROR != 0;
        let mut total = 0;
        while let Some(&first) = text.first() {
            if matches!(first, 0xC0 | 0xC1 | 0xF5 | 0xFF) && !ignore_errors {
                return 0;
            }
            let Some((character, length)) = decode(text) else {
                if !ignore_errors {
                    return 0;
                }
                text = &text[1..];
                continue;
            };
            text = &text[length..];

            if !out.is_null() {
                if total >= outsize {
                    return 0;
                }
                // SAFETY: `total` is within the caller's buffer.
                unsafe { *out.add(total) = character };
                if is_surrogate(character) {
                    if !ignore_errors {
                        return 0;
                    }
                    continue;
                }
                if character == BOM && flags & SKIP_BOM != 0 {
                    continue;
                }
            }
            total += 1;
        }
        total
    }

    #[no_mangle]
    pub unsafe extern "C" fn wchar_to_utf8(
        input: *const u32,
        insize: usize,
        out: *mut c_char,
        outsize: usize,
        flags: c_int,
    ) -> usize {
        if input.is_null() || (outsize == 0 && !out.is_null()) {
            return 0;
        }
        let mut total = 0;
        for index in 0.. {
            if insize != 0 && index == insize {
                break;
            }
            // SAFETY: the index is within the size, or no terminator has been seen yet.
            let character = unsafe { *input.add(index) };
            if character == 0 && insize == 0 {
                break;
            }
            // Negative in C, where wchar_t is usually signed.
            if is_surrogate(character) || character > 0x7FFF_FFFF {
                if flags & IGNORE_ERROR == 0 {
                    return 0;
                }
                continue;
            }
            if character == BOM && flags & SKIP_BOM != 0 {
                continue;
            }

            let (length, marker) = match character {
                0..=0x7F => (1, 0x00),
                0x80..=0x7FF => (2, 0xC0),
                0x800..=0xFFFF => (3, 0xE0),
                0x1_0000..=0x1F_FFFF => (4, 0xF0),
                0x20_0000..=0x3FF_FFFF => (5, 0xF8),
                _ => (6, 0xFC),
            };
            if !out.is_null() {
                if outsize - total < length {
                    return 0;
                }
                let mut rest = character;
                for position in (0..length).rev() {
                    let byte = if position == 0 {
                        marker | rest as u8
                    } else {
                        0x80 | (rest & 0x3F) as u8
                    };
                    rest >>= 6;
                    // SAFETY: the sequence was just checked to fit.
                    unsafe { *out.add(total + position) = byte as c_char };
                }
            }
            total += length;
        }
        total
    }
}
