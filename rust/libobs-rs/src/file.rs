//! Files whose names come from C.

use std::ffi::c_char;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;

/// # Safety
/// `path` must be null or a terminated string.
pub unsafe fn path(path: *const c_char) -> Option<PathBuf> {
    // SAFETY: guaranteed by the caller.
    unsafe { crate::mem::text(path) }.map(from_bytes)
}

#[cfg(unix)]
pub fn from_bytes(path: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(path).into()
}

#[cfg(windows)]
pub fn from_bytes(path: &[u8]) -> PathBuf {
    String::from_utf8_lossy(path).into_owned().into()
}

/// Reads the rest of a text file, without a byte order mark and up to the first
/// terminator, which is where C would stop.
pub fn read_text(mut file: File) -> io::Result<Vec<u8>> {
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    if text.starts_with(b"\xEF\xBB\xBF") {
        text.drain(..3);
    }
    if let Some(end) = memchr::memchr(0, &text) {
        text.truncate(end);
    }
    Ok(text)
}
