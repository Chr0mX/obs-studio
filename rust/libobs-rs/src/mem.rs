//! Memory that is shared with C.

use crate::bmem::{bfree, bmalloc, brealloc};
use std::ffi::{c_char, CStr};
use std::{mem, ptr, slice};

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
        mem::forget(self);
        raw
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: `data` is null, which bfree accepts, or owned by this buffer.
        unsafe { bfree(self.data.cast()) }
    }
}

/// `DARRAY` (`util/darray.h`): `len` elements at `data`, in libobs's allocator.
///
/// It is a plain C structure, so nothing is released when it goes out of scope.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Array<T> {
    data: *mut T,
    len: usize,
    capacity: usize,
}

impl<T: Copy> Array<T> {
    pub const fn new() -> Self {
        Self {
            data: ptr::null_mut(),
            len: 0,
            capacity: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn as_ptr(&self) -> *mut T {
        self.data
    }

    pub fn as_slice(&self) -> &[T] {
        if self.data.is_null() {
            return &[];
        }
        // SAFETY: this is what the structure stands for.
        unsafe { slice::from_raw_parts(self.data, self.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [T] {
        if self.data.is_null() {
            return &mut [];
        }
        // SAFETY: this is what the structure stands for.
        unsafe { slice::from_raw_parts_mut(self.data, self.len) }
    }

    fn reserve(&mut self, needed: usize) {
        if needed > self.capacity {
            let capacity = needed.max(self.capacity.saturating_mul(2));
            let bytes = capacity.checked_mul(size_of::<T>()).expect("array size overflow");
            // SAFETY: `data` is null or came from this allocator.
            self.data = unsafe { brealloc(self.data.cast(), bytes) }.cast();
            self.capacity = capacity;
        }
    }

    /// `items` must not be part of this array.
    pub fn extend(&mut self, items: &[T]) {
        self.reserve(self.len + items.len());
        // SAFETY: there is room for the items, and they are not in this array.
        unsafe { ptr::copy_nonoverlapping(items.as_ptr(), self.data.add(self.len), items.len()) };
        self.len += items.len();
    }

    pub fn push(&mut self, item: T) {
        self.extend(&[item]);
    }

    pub fn remove(&mut self, index: usize) {
        self.as_mut_slice().copy_within(index + 1.., index);
        self.len -= 1;
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn free(&mut self) {
        // SAFETY: `data` is null or came from this allocator, and is forgotten here.
        unsafe { bfree(self.data.cast()) };
        *self = Self::new();
    }
}

/// Copies text into a string for C to free.
pub fn string(text: &[u8]) -> *mut c_char {
    // SAFETY: the memory has room for the text and its terminator.
    unsafe {
        let copy: *mut u8 = bmalloc(text.len() + 1).cast();
        ptr::copy_nonoverlapping(text.as_ptr(), copy, text.len());
        *copy.add(text.len()) = 0;
        copy.cast()
    }
}

/// The text of a C string, or `None` for a null pointer.
///
/// # Safety
/// `text` must be null or point to a terminated string that outlives the result.
pub unsafe fn text<'a>(text: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: guaranteed by the caller.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_bytes())
}

/// Replaces every occurrence of `find`, from left to right.
pub fn replace(text: &[u8], find: &[u8], with: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = memchr::memmem::find(rest, find).filter(|_| !find.is_empty()) {
        result.extend_from_slice(&rest[..at]);
        result.extend_from_slice(with);
        rest = &rest[at + find.len()..];
    }
    result.extend_from_slice(rest);
    result
}
