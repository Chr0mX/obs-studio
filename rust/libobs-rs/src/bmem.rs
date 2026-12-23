//! The allocator behind everything libobs passes around (`util/bmem.h`).
//!
//! Memory is aligned for SIMD code, and allocations are counted so that leaks can be
//! reported at shutdown. Running out of memory ends the process.

use std::ffi::{c_char, c_int, c_long, c_ulong, c_void};
use std::ptr;
use std::sync::atomic::{AtomicIsize, Ordering};

const ALIGNMENT: usize = 32;

static ALLOCATIONS: AtomicIsize = AtomicIsize::new(0);

extern "C" {
    fn bcrash(format: *const c_char, ...) -> !;
    fn os_breakpoint();
    fn os_oom();
}

#[cfg(windows)]
mod aligned {
    use super::{c_void, ALIGNMENT};

    extern "C" {
        fn _aligned_malloc(size: usize, alignment: usize) -> *mut c_void;
        fn _aligned_realloc(ptr: *mut c_void, size: usize, alignment: usize) -> *mut c_void;
        fn _aligned_free(ptr: *mut c_void);
    }

    pub unsafe fn malloc(size: usize) -> *mut c_void {
        // SAFETY: the alignment is a power of two.
        unsafe { _aligned_malloc(size, ALIGNMENT) }
    }

    pub unsafe fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
        // SAFETY: the caller passes null or a pointer from this module.
        unsafe { _aligned_realloc(ptr, size, ALIGNMENT) }
    }

    pub unsafe fn free(ptr: *mut c_void) {
        // SAFETY: the caller passes null or a pointer from this module.
        unsafe { _aligned_free(ptr) }
    }
}

/// POSIX has no aligned `realloc`, so each block is made larger and its start moved up.
/// The byte in front of the returned pointer holds the distance, 1 to `ALIGNMENT`.
#[cfg(not(windows))]
mod aligned {
    use super::{c_void, ptr, ALIGNMENT};

    mod system {
        use super::c_void;

        extern "C" {
            pub fn malloc(size: usize) -> *mut c_void;
            pub fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
            pub fn free(ptr: *mut c_void);
        }
    }

    fn distance(block: *mut u8) -> usize {
        ALIGNMENT - block.addr() % ALIGNMENT
    }

    /// # Safety
    /// `block` must be null or have room for `ALIGNMENT` more bytes than are used.
    unsafe fn mark(block: *mut u8) -> *mut c_void {
        if block.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: the distance is at least 1 and at most the extra room.
        unsafe {
            let aligned = block.add(distance(block));
            *aligned.sub(1) = distance(block) as u8;
            aligned.cast()
        }
    }

    pub unsafe fn malloc(size: usize) -> *mut c_void {
        let Some(total) = size.checked_add(ALIGNMENT) else {
            return ptr::null_mut();
        };
        // SAFETY: the block has the extra room.
        unsafe { mark(system::malloc(total).cast()) }
    }

    pub unsafe fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
        if ptr.is_null() {
            // SAFETY: plain allocation.
            return unsafe { malloc(size) };
        }
        let Some(total) = size.checked_add(ALIGNMENT) else {
            return ptr::null_mut();
        };
        // SAFETY: the caller passes a pointer from this module, which has the distance
        // in front of it. `size` bytes after either distance are inside the new block.
        unsafe {
            let old = usize::from(*ptr.cast::<u8>().sub(1));
            let block: *mut u8 = system::realloc(ptr.cast::<u8>().sub(old).cast(), total).cast();
            if block.is_null() {
                return ptr::null_mut();
            }
            let new = distance(block);
            if new != old {
                ptr::copy(block.add(old), block.add(new), size);
            }
            mark(block)
        }
    }

    pub unsafe fn free(ptr: *mut c_void) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: as in `realloc`.
        unsafe { system::free(ptr.cast::<u8>().sub(usize::from(*ptr.cast::<u8>().sub(1))).cast()) }
    }
}

fn checked(ptr: *mut c_void, size: usize) -> *mut c_void {
    if ptr.is_null() {
        // SAFETY: the format matches the argument.
        unsafe {
            os_oom();
            bcrash(
                c"Out of memory while trying to allocate %lu bytes".as_ptr(),
                size as c_ulong,
            );
        }
    }
    ptr
}

#[no_mangle]
pub unsafe extern "C" fn bmalloc(size: usize) -> *mut c_void {
    if size == 0 {
        // SAFETY: neither takes arguments that could be wrong.
        unsafe {
            os_breakpoint();
            bcrash(c"bmalloc: Allocating 0 bytes is broken behavior, please fix your code!".as_ptr());
        }
    }
    // SAFETY: plain allocation.
    let ptr = checked(unsafe { aligned::malloc(size) }, size);
    ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    ptr
}

#[no_mangle]
pub unsafe extern "C" fn brealloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    if size == 0 {
        // SAFETY: neither takes arguments that could be wrong.
        unsafe {
            os_breakpoint();
            bcrash(c"brealloc: Allocating 0 bytes is broken behavior, please fix your code!".as_ptr());
        }
    }
    if ptr.is_null() {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: the caller passes null or a pointer from this allocator.
    checked(unsafe { aligned::realloc(ptr, size) }, size)
}

#[no_mangle]
pub unsafe extern "C" fn bfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        ALLOCATIONS.fetch_sub(1, Ordering::Relaxed);
        // SAFETY: the caller passes a pointer from this allocator.
        unsafe { aligned::free(ptr) }
    }
}

#[no_mangle]
pub extern "C" fn bnum_allocs() -> c_long {
    ALLOCATIONS.load(Ordering::Relaxed) as c_long
}

#[no_mangle]
pub extern "C" fn base_get_alignment() -> c_int {
    ALIGNMENT as c_int
}

#[no_mangle]
pub unsafe extern "C" fn bmemdup(data: *const c_void, size: usize) -> *mut c_void {
    // SAFETY: the caller passes `size` readable bytes, and the copy is new memory.
    unsafe {
        let copy = bmalloc(size);
        ptr::copy_nonoverlapping(data.cast::<u8>(), copy.cast::<u8>(), size);
        copy
    }
}
