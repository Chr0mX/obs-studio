//! Writes to OBS's log.

use std::ffi::{c_char, c_int, CString};

#[derive(Clone, Copy)]
#[repr(i32)]
pub enum Level {
    Error = 100,
    Warning = 200,
}

extern "C" {
    fn blog(level: c_int, format: *const c_char, ...);
}

pub fn log(level: Level, message: impl Into<Vec<u8>>) {
    // Text from C cannot contain a terminator.
    let message = CString::new(message).unwrap_or_default();
    // SAFETY: the format takes one string.
    unsafe { blog(level as c_int, c"%s".as_ptr(), message.as_ptr()) }
}

/// Text from C for use in a message.
pub fn shown(text: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(text)
}
