//! The equivalent of `OBS_MODULE_USE_DEFAULT_LOCALE`.

use std::ffi::{c_char, CStr};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use obs_sys::{lookup_t, obs_module_load_locale, text_lookup_destroy, text_lookup_getstr};

use crate::module_pointer;

static LOOKUP: AtomicPtr<lookup_t> = AtomicPtr::new(ptr::null_mut());

/// Translates `key`, falling back to the key itself. The result stays valid
/// until the locale is next changed.
pub fn text(key: &'static CStr) -> *const c_char {
    let mut out = key.as_ptr();
    // SAFETY: the lookup is live or null (which libobs accepts), and `out` is
    // only written with a string the lookup owns.
    unsafe { text_lookup_getstr(LOOKUP.load(Ordering::Acquire), key.as_ptr(), &mut out) };
    out
}

fn replace(lookup: *mut lookup_t) {
    let old = LOOKUP.swap(lookup, Ordering::AcqRel);
    // SAFETY: `old` was created by libobs and is no longer reachable from here;
    // libobs changes locale only while no other module callback is running.
    unsafe { text_lookup_destroy(old) };
}

#[no_mangle]
unsafe extern "C" fn obs_module_set_locale(locale: *const c_char) {
    // SAFETY: libobs sets the module pointer first and passes a valid locale.
    replace(unsafe { obs_module_load_locale(module_pointer(), c"en-US".as_ptr(), locale) });
}

#[no_mangle]
unsafe extern "C" fn obs_module_free_locale() {
    replace(ptr::null_mut());
}

#[no_mangle]
unsafe extern "C" fn obs_module_get_string(key: *const c_char, out: *mut *const c_char) -> bool {
    // SAFETY: libobs passes a valid key and output location.
    unsafe { text_lookup_getstr(LOOKUP.load(Ordering::Acquire), key, out) }
}
