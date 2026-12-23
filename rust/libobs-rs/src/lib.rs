//! The parts of libobs that have been rewritten in Rust.
//!
//! The crate is linked into libobs as a static library and exports the functions
//! declared in the C headers, so callers cannot tell which language is behind them.
//! `exports.txt` lists them; `tests/against_c.rs` compares them with the C originals.
//!
//! Every `unsafe extern "C"` function here has the contract its C header implies:
//! pointers are valid for the sizes passed with them, and buffers returned through
//! out-parameters come from `bmalloc` and are released by the caller with `bfree`.

#![allow(clippy::missing_safety_doc, clippy::new_without_default)]

pub mod av1;
pub mod avc;
pub mod bitstream;
pub mod bmem;
pub mod buffered_file;
pub mod callback;
pub mod cf_lexer;
pub mod cf_parser;
pub mod config_file;
pub mod crc32;
pub mod dstr;
mod file;
pub mod hevc;
pub mod lexer;
mod log;
mod mem;
pub mod nal;
pub mod packet;
pub mod serializer;
mod sync;
pub mod task;
pub mod text_lookup;
pub mod utf8;

/// # Safety
/// `data` must be valid for reading `size` bytes, or `size` must be 0.
unsafe fn bytes<'a>(data: *const u8, size: usize) -> &'a [u8] {
    if size == 0 || data.is_null() {
        &[]
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { std::slice::from_raw_parts(data, size) }
    }
}
