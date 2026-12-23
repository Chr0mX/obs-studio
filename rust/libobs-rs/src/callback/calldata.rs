//! Named parameters for procedures and signals (`callback/calldata.h`).
//!
//! They are kept in one block of memory, so that they can live on the stack:
//! name size, name, data size and data for each, then a name size of 0. Names and strings
//! include their terminator.

use crate::bmem::{bmalloc, brealloc};
use crate::log::{log, Level};
use crate::mem::text;
use std::ffi::{c_char, c_void};
use std::{ptr, slice};

const WORD: usize = size_of::<usize>();
const MIN_CAPACITY: usize = 128;

#[repr(C)]
pub struct CallData {
    stack: *mut u8,
    size: usize,
    capacity: usize,
    /// The memory belongs to the caller and cannot grow.
    fixed: bool,
}

/// Where the data of a parameter is, without its size.
struct Data {
    start: usize,
    size: usize,
}

fn read_size(stack: &[u8], at: usize) -> Option<usize> {
    let word = stack.get(at..)?.first_chunk()?;
    Some(usize::from_ne_bytes(*word))
}

/// Finds a parameter by its name, without terminator.
fn find(stack: &[u8], name: &[u8]) -> Option<Data> {
    let mut at = 0;
    loop {
        let name_size = read_size(stack, at)?;
        if name_size == 0 {
            return None;
        }
        let found = stack.get(at + WORD..)?.get(..name_size)?;
        at += WORD + name_size;
        let data = Data {
            start: at + WORD,
            size: read_size(stack, at)?,
        };
        if found.split_last() == Some((&0, name)) {
            return Some(data);
        }
        at = data.start.checked_add(data.size)?;
    }
}

impl CallData {
    fn stack(&self) -> &[u8] {
        // SAFETY: this is what the structure stands for.
        unsafe { crate::bytes(self.stack, self.size) }
    }

    /// Makes room for `size` bytes and sets the size. Returns false if there is none.
    fn resize(&mut self, size: usize) -> bool {
        // SAFETY: the stack is null or came from this allocator, unless it is fixed.
        unsafe {
            if self.stack.is_null() {
                self.capacity = size.max(MIN_CAPACITY);
                self.stack = bmalloc(self.capacity).cast();
            } else if size >= self.capacity {
                if self.fixed {
                    log(Level::Error, "Tried to go above fixed calldata stack size!");
                    return false;
                }
                self.capacity = size.max(self.capacity * 2);
                self.stack = brealloc(self.stack.cast(), self.capacity).cast();
            }
        }
        self.size = size;
        true
    }

    /// Writes consecutive bytes that are inside the stack.
    ///
    /// # Safety
    /// The pointers must be valid for the sizes next to them and not be in the stack.
    unsafe fn write(&mut self, mut at: usize, parts: &[(*const u8, usize)]) {
        for &(part, size) in parts {
            debug_assert!(at + size <= self.size);
            if size != 0 {
                // SAFETY: the caller made room, and guarantees the pointers.
                unsafe { ptr::copy_nonoverlapping(part, self.stack.add(at), size) };
            }
            at += size;
        }
    }

    /// # Safety
    /// `data` must be valid for `size` bytes.
    unsafe fn set(&mut self, name: &[u8], data: *const u8, size: usize) {
        if self.stack.is_null() && self.fixed {
            return;
        }
        // Data read from this block may move when it changes.
        let copy;
        let mut data = data;
        if size != 0 && self.stack().as_ptr_range().contains(&data) {
            // SAFETY: guaranteed by the caller.
            copy = unsafe { slice::from_raw_parts(data, size) }.to_vec();
            data = copy.as_ptr();
        }
        let size_bytes = size.to_ne_bytes();

        match find(self.stack(), name) {
            Some(Data { start, size: old }) => {
                let end = start + old;
                let rest = self.size - end;
                if size > old && !self.resize(self.size + size - old) {
                    return;
                }
                // SAFETY: the rest is moved within the stack, which now has the larger of
                // the two sizes.
                unsafe {
                    ptr::copy(self.stack.add(end), self.stack.add(start + size), rest);
                    self.size = start + size + rest;
                    self.write(start - WORD, &[(size_bytes.as_ptr(), WORD), (data, size)]);
                }
            }
            None => {
                // The end marker is replaced and written again.
                let start = self.size.saturating_sub(WORD);
                let name_size = name.len() + 1;
                let name_size_bytes = name_size.to_ne_bytes();
                if !self.resize(start + WORD + name_size + WORD + size + WORD) {
                    return;
                }
                let parts = [
                    (name_size_bytes.as_ptr(), WORD),
                    (name.as_ptr(), name.len()),
                    ([0].as_ptr(), 1),
                    (size_bytes.as_ptr(), WORD),
                    (data, size),
                    ([0; WORD].as_ptr(), WORD),
                ];
                // SAFETY: there is room for all parts.
                unsafe { self.write(start, &parts) };
            }
        }
    }
}

/// The block and a name that is not empty.
///
/// # Safety
/// `data` must be null or valid, and `name` null or terminated.
unsafe fn arguments<'a>(data: *const CallData, name: *const c_char) -> Option<(&'a CallData, &'a [u8])> {
    // SAFETY: guaranteed by the caller.
    unsafe { data.as_ref().zip(text(name).filter(|name| !name.is_empty())) }
}

/// Copies a value. Returns false if there is none or it has another size.
#[no_mangle]
pub unsafe extern "C" fn calldata_get_data(
    data: *const CallData,
    name: *const c_char,
    out: *mut c_void,
    size: usize,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let value = unsafe { arguments(data, name) }.and_then(|(data, name)| {
        let found = find(data.stack(), name).filter(|found| found.size == size)?;
        data.stack().get(found.start..)?.get(..size)
    });
    if let Some(value) = value {
        // SAFETY: the caller has room for `size` bytes.
        unsafe { ptr::copy_nonoverlapping(value.as_ptr(), out.cast(), size) };
    }
    value.is_some()
}

#[no_mangle]
pub unsafe extern "C" fn calldata_set_data(
    data: *mut CallData,
    name: *const c_char,
    value: *const c_void,
    size: usize,
) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        if let Some((_, name)) = arguments(data, name) {
            (*data).set(name, value.cast(), size);
        }
    }
}

/// Returns a string inside the block, or null if the value is empty.
#[no_mangle]
pub unsafe extern "C" fn calldata_get_string(
    data: *const CallData,
    name: *const c_char,
    out: *mut *const c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let Some((data, name)) = arguments(data, name) else {
            return false;
        };
        let Some(found) = find(data.stack(), name) else {
            return false;
        };
        *out = if found.size == 0 {
            ptr::null()
        } else {
            data.stack.add(found.start).cast()
        };
        true
    }
}
