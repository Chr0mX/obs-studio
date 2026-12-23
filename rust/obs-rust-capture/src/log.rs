//! Logging through libobs, and the panic barrier for its callbacks.

use std::ffi::{c_int, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};

pub fn write(level: u32, message: &str) {
    // An interior NUL would only come from an OS string; drop the line's tail.
    let text = message.split('\0').next().unwrap_or_default();
    let Ok(line) = CString::new(format!("[rust-display-capture] {text}")) else {
        return;
    };
    // SAFETY: "%s" consumes exactly the one NUL-terminated argument supplied.
    unsafe { obs_sys::blog(level as c_int, c"%s".as_ptr(), line.as_ptr()) };
}

macro_rules! info {
    ($($arg:tt)*) => { $crate::log::write(obs_sys::LOG_INFO, &format!($($arg)*)) };
}
macro_rules! warning {
    ($($arg:tt)*) => { $crate::log::write(obs_sys::LOG_WARNING, &format!($($arg)*)) };
}
pub(crate) use {info, warning};

/// Runs a libobs callback body. A panic must not cross into C, so it is logged
/// and `fallback` is returned instead.
pub fn guard<R>(callback: &str, fallback: R, body: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(body)).unwrap_or_else(|_| {
        write(obs_sys::LOG_ERROR, &format!("internal error in {callback}"));
        fallback
    })
}
