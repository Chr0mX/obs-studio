//! OBS display capture with a dedicated capture thread. See `../README.md`.

mod cursor;
mod draw;
mod engine;
mod locale;
mod log;
mod platform;
mod source;

use std::ffi::c_char;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use obs_sys::{obs_module_t, LIBOBS_API_MAJOR_VER, LIBOBS_API_MINOR_VER};

static MODULE: AtomicPtr<obs_module_t> = AtomicPtr::new(ptr::null_mut());

fn module_pointer() -> *mut obs_module_t {
    MODULE.load(Ordering::Acquire)
}

/// The libobs version to claim, as `major.minor`. libobs refuses modules built
/// for a newer version than itself, so `OBS_API` can lower it at build time.
const API_VERSION: u32 = match option_env!("OBS_API") {
    Some(text) => parse_version(text),
    None => LIBOBS_API_MAJOR_VER << 24 | LIBOBS_API_MINOR_VER << 16,
};

const fn parse_version(text: &str) -> u32 {
    let bytes = text.as_bytes();
    let (mut parts, mut part, mut i) = ([0u32; 2], 0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'.' if part == 0 => part = 1,
            digit @ b'0'..=b'9' => parts[part] = parts[part] * 10 + (digit - b'0') as u32,
            _ => panic!("OBS_API must look like 32.0"),
        }
        i += 1;
    }
    assert!(
        part == 1 && parts[0] > 0 && parts[0] < 256 && parts[1] < 256,
        "OBS_API must look like 32.0"
    );
    parts[0] << 24 | parts[1] << 16
}

#[no_mangle]
unsafe extern "C" fn obs_module_set_pointer(module: *mut obs_module_t) {
    MODULE.store(module, Ordering::Release);
}

#[no_mangle]
unsafe extern "C" fn obs_module_ver() -> u32 {
    API_VERSION
}

#[no_mangle]
unsafe extern "C" fn obs_module_name() -> *const c_char {
    c"Rust Display Capture".as_ptr()
}

#[no_mangle]
unsafe extern "C" fn obs_module_description() -> *const c_char {
    c"Display capture on a dedicated thread using DXGI desktop duplication".as_ptr()
}

#[no_mangle]
unsafe extern "C" fn obs_module_load() -> bool {
    log::guard("obs_module_load", false, || {
        if let Err(reason) = platform::supported() {
            log::warning!("not available: {reason}");
            return false;
        }
        source::register();
        true
    })
}

#[no_mangle]
unsafe extern "C" fn obs_module_unload() {
    log::guard("obs_module_unload", (), engine::shut_down);
}

#[cfg(test)]
mod tests {
    use super::parse_version;

    #[test]
    fn api_version_encoding() {
        assert_eq!(parse_version("32.0"), 32 << 24);
        assert_eq!(parse_version("31.1"), 31 << 24 | 1 << 16);
    }
}
