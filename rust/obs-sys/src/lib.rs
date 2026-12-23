//! Raw libobs bindings, generated from this repository's headers by
//! `regenerate.sh`. `bindings.rs` carries compile-time layout assertions for
//! every struct whose fields are accessed from Rust.

#![no_std]
#![allow(non_camel_case_types, non_upper_case_globals, non_snake_case)]
#![allow(clippy::all, clippy::undocumented_unsafe_blocks)]

mod bindings;
pub use bindings::*;

/// Functions `graphics.h` declares only under `_WIN32`, which the generator does
/// not see because it runs against the host's headers.
#[cfg(windows)]
mod windows_only {
    use crate::gs_texture_t;

    #[link(name = "obs", kind = "raw-dylib")]
    unsafe extern "C" {
        pub fn gs_texture_open_shared(handle: u32) -> *mut gs_texture_t;
        pub fn gs_texture_acquire_sync(tex: *mut gs_texture_t, key: u64, ms: u32) -> i32;
        pub fn gs_texture_release_sync(tex: *mut gs_texture_t, key: u64) -> i32;
    }
}
#[cfg(windows)]
pub use windows_only::*;
