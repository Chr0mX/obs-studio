//! Annex B byte streams, shared by H.264 and HEVC (`obs-nal.h`).

use crate::bytes;
use memchr::memmem::Finder;
use std::sync::LazyLock;

pub const PRIORITY_DISPOSABLE: i32 = 0;
pub const PRIORITY_HIGH: i32 = 2;
pub const PRIORITY_HIGHEST: i32 = 3;

static START_CODE: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(&[0, 0, 1]));

/// Index of the first start code at or after `from`, or `data.len()`. A zero byte in
/// front of a three-byte start code belongs to it. As in FFmpeg, a start code that
/// nothing follows does not count.
fn find_start_code(data: &[u8], from: usize) -> usize {
    let searchable = data.len().saturating_sub(1);
    let Some(offset) = data.get(from..searchable).and_then(|rest| START_CODE.find(rest)) else {
        return data.len();
    };
    let found = from + offset;
    if offset > 0 && data[found - 1] == 0 {
        found - 1
    } else {
        found
    }
}

pub struct Unit<'a> {
    /// The byte after the start code, which holds the unit's type. Two adjacent start
    /// codes make an empty unit, and this is then the second one's first byte.
    pub header: u8,
    pub with_start_code: &'a [u8],
    pub payload: &'a [u8],
}

pub struct Units<'a> {
    data: &'a [u8],
    next: usize,
}

pub fn units(data: &[u8]) -> Units<'_> {
    Units {
        data,
        next: find_start_code(data, 0),
    }
}

impl<'a> Iterator for Units<'a> {
    type Item = Unit<'a>;

    fn next(&mut self) -> Option<Unit<'a>> {
        let code = self.next;
        // The start code is any number of zeros and the first other byte.
        let one = self.data[code..].iter().position(|&byte| byte != 0)?;
        let start = code + one + 1;
        if start == self.data.len() {
            self.next = start;
            return None;
        }
        self.next = find_start_code(self.data, start);
        Some(Unit {
            header: self.data[start],
            with_start_code: &self.data[code..self.next],
            payload: &self.data[start..self.next],
        })
    }
}

#[no_mangle]
pub unsafe extern "C" fn obs_nal_find_startcode(p: *const u8, end: *const u8) -> *const u8 {
    let size = (end as usize).saturating_sub(p as usize);
    // SAFETY: the caller passes the bounds of one buffer.
    let data = unsafe { bytes(p, size) };
    if data.is_empty() {
        return end;
    }
    data[find_start_code(data, 0)..].as_ptr()
}
