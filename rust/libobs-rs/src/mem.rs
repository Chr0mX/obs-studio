//! Buffers that are handed to C.

use std::ffi::c_void;
use std::ptr;

extern "C" {
    fn bmalloc(size: usize) -> *mut c_void;
    fn brealloc(ptr: *mut c_void, size: usize) -> *mut c_void;
    fn bfree(ptr: *mut c_void);
}

/// A growable byte buffer in libobs's allocator. Like `DARRAY`, it allocates nothing
/// until something is written.
pub struct Buffer {
    data: *mut u8,
    len: usize,
    capacity: usize,
    /// Size of the first allocation.
    expected: usize,
}

impl Buffer {
    pub fn expecting(bytes: usize) -> Self {
        Self {
            data: ptr::null_mut(),
            len: 0,
            capacity: 0,
            expected: bytes,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let needed = self.len.checked_add(bytes.len()).expect("buffer size overflow");
        if needed > self.capacity {
            let capacity = needed.max(self.expected).max(self.capacity.saturating_mul(2));
            // SAFETY: `data` is null or came from this allocator. bmalloc and
            // brealloc end the process instead of returning null.
            self.data = unsafe {
                if self.data.is_null() {
                    bmalloc(capacity)
                } else {
                    brealloc(self.data.cast(), capacity)
                }
            }
            .cast();
            self.capacity = capacity;
        }
        // SAFETY: the buffer has room for `needed` bytes, and a slice borrowed by the
        // caller cannot overlap memory this buffer owns.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(self.len), bytes.len()) };
        self.len = needed;
    }

    /// Passes ownership to C. The pointer is null if nothing was written.
    pub fn into_raw(self) -> (*mut u8, usize) {
        let raw = (self.data, self.len);
        std::mem::forget(self);
        raw
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: `data` is null, which bfree accepts, or owned by this buffer.
        unsafe { bfree(self.data.cast()) }
    }
}
