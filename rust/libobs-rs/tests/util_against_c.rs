//! Runs the Rust and C versions of `libobs/util` and `libobs/callback` on the same input.
//! See `rust/PORTING.md` for the differences that are intended, which these tests avoid.

mod common;

use common::{no_leaks, same, Random};
use libobs_rs as _;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, process, slice, thread};

#[cfg(windows)]
type Wide = u16;
#[cfg(not(windows))]
type Wide = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct Dstr {
    array: *mut c_char,
    len: usize,
    capacity: usize,
}

#[repr(C)]
struct StrRef {
    array: *const c_char,
    len: usize,
}

#[repr(C)]
struct CallData {
    stack: *mut u8,
    size: usize,
    capacity: usize,
    fixed: bool,
}

#[repr(C)]
struct ArrayOutput {
    bytes: *mut u8,
    len: usize,
    capacity: usize,
    position: usize,
}

#[repr(C)]
struct Serializer {
    data: *mut c_void,
    read: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> usize>,
    write: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> usize>,
    seek: Option<unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64>,
    get_pos: Option<unsafe extern "C" fn(*mut c_void) -> i64>,
}

type Handler = *mut c_void;
type Function = unsafe extern "C" fn(*mut c_void, *mut CallData);
type GlobalFunction = unsafe extern "C" fn(*mut c_void, *const c_char, *mut CallData);
type Task = unsafe extern "C" fn(*mut c_void);

/// Declares each function twice: in `rust`, and in `c` with the name it has there.
macro_rules! api {
    ($(fn $name:ident = $c_name:literal($($arg:ident: $type:ty),*) $(-> $result:ty)?;)*) => {
        mod rust {
            use super::*;
            extern "C" { $(pub fn $name($($arg: $type),*) $(-> $result)?;)* }
        }
        #[allow(dead_code)]
        mod c {
            use super::*;
            extern "C" { $(#[link_name = $c_name] pub fn $name($($arg: $type),*) $(-> $result)?;)* }
        }
    };
}

api! {
    fn bmalloc = "c_bmalloc"(size: usize) -> *mut c_void;
    fn brealloc = "c_brealloc"(ptr: *mut c_void, size: usize) -> *mut c_void;
    fn bfree = "c_bfree"(ptr: *mut c_void);
    fn base_get_alignment = "c_base_get_alignment"() -> c_int;
    fn bmemdup = "c_bmemdup"(ptr: *const c_void, size: usize) -> *mut c_void;
    fn astrcmpi = "c_astrcmpi"(str1: *const c_char, str2: *const c_char) -> c_int;
    fn wstrcmpi = "c_wstrcmpi"(str1: *const Wide, str2: *const Wide) -> c_int;
    fn astrcmp_n = "c_astrcmp_n"(str1: *const c_char, str2: *const c_char, n: usize) -> c_int;
    fn wstrcmp_n = "c_wstrcmp_n"(str1: *const Wide, str2: *const Wide, n: usize) -> c_int;
    fn astrcmpi_n = "c_astrcmpi_n"(str1: *const c_char, str2: *const c_char, n: usize) -> c_int;
    fn wstrcmpi_n = "c_wstrcmpi_n"(str1: *const Wide, str2: *const Wide, n: usize) -> c_int;
    fn astrstri = "c_astrstri"(text: *const c_char, find: *const c_char) -> *mut c_char;
    fn wstrstri = "c_wstrstri"(text: *const Wide, find: *const Wide) -> *mut Wide;
    fn strdepad = "c_strdepad"(text: *mut c_char) -> *mut c_char;
    fn wcsdepad = "c_wcsdepad"(text: *mut Wide) -> *mut Wide;
    fn strlist_split = "c_strlist_split"(text: *const c_char, split_ch: c_char, include_empty: bool) -> *mut *mut c_char;
    fn strlist_free = "c_strlist_free"(strlist: *mut *mut c_char);
    fn dstr_init_copy_strref = "c_dstr_init_copy_strref"(dst: *mut Dstr, src: *const StrRef);
    fn dstr_copy = "c_dstr_copy"(dst: *mut Dstr, array: *const c_char);
    fn dstr_copy_strref = "c_dstr_copy_strref"(dst: *mut Dstr, src: *const StrRef);
    fn dstr_ncopy = "c_dstr_ncopy"(dst: *mut Dstr, array: *const c_char, len: usize);
    fn dstr_ncopy_dstr = "c_dstr_ncopy_dstr"(dst: *mut Dstr, src: *const Dstr, len: usize);
    fn dstr_cat_dstr = "c_dstr_cat_dstr"(dst: *mut Dstr, text: *const Dstr);
    fn dstr_cat_strref = "c_dstr_cat_strref"(dst: *mut Dstr, text: *const StrRef);
    fn dstr_ncat = "c_dstr_ncat"(dst: *mut Dstr, array: *const c_char, len: usize);
    fn dstr_ncat_dstr = "c_dstr_ncat_dstr"(dst: *mut Dstr, text: *const Dstr, len: usize);
    fn dstr_insert = "c_dstr_insert"(dst: *mut Dstr, idx: usize, array: *const c_char);
    fn dstr_insert_dstr = "c_dstr_insert_dstr"(dst: *mut Dstr, idx: usize, text: *const Dstr);
    fn dstr_insert_ch = "c_dstr_insert_ch"(dst: *mut Dstr, idx: usize, ch: c_char);
    fn dstr_remove = "c_dstr_remove"(dst: *mut Dstr, idx: usize, count: usize);
    fn dstr_safe_printf = "c_dstr_safe_printf"(dst: *mut Dstr, format: *const c_char, val1: *const c_char, val2: *const c_char, val3: *const c_char, val4: *const c_char);
    fn dstr_replace = "c_dstr_replace"(text: *mut Dstr, find: *const c_char, replace: *const c_char);
    fn dstr_depad = "c_dstr_depad"(dst: *mut Dstr);
    fn dstr_left = "c_dstr_left"(dst: *mut Dstr, text: *const Dstr, pos: usize);
    fn dstr_mid = "c_dstr_mid"(dst: *mut Dstr, text: *const Dstr, start: usize, count: usize);
    fn dstr_right = "c_dstr_right"(dst: *mut Dstr, text: *const Dstr, pos: usize);
    fn dstr_from_wcs = "c_dstr_from_wcs"(dst: *mut Dstr, wstr: *const Wide);
    fn dstr_to_wcs = "c_dstr_to_wcs"(text: *const Dstr) -> *mut Wide;
    fn dstr_to_upper = "c_dstr_to_upper"(text: *mut Dstr);
    fn dstr_to_lower = "c_dstr_to_lower"(text: *mut Dstr);
    fn strref_cmp = "c_strref_cmp"(str1: *const StrRef, str2: *const c_char) -> c_int;
    fn strref_cmpi = "c_strref_cmpi"(str1: *const StrRef, str2: *const c_char) -> c_int;
    fn strref_cmp_strref = "c_strref_cmp_strref"(str1: *const StrRef, str2: *const StrRef) -> c_int;
    fn strref_cmpi_strref = "c_strref_cmpi_strref"(str1: *const StrRef, str2: *const StrRef) -> c_int;
    fn valid_int_str = "c_valid_int_str"(text: *const c_char, n: usize) -> bool;
    fn valid_float_str = "c_valid_float_str"(text: *const c_char, n: usize) -> bool;
    fn text_lookup_create = "c_text_lookup_create"(path: *const c_char) -> Handler;
    fn text_lookup_add = "c_text_lookup_add"(lookup: Handler, path: *const c_char) -> bool;
    fn text_lookup_destroy = "c_text_lookup_destroy"(lookup: Handler);
    fn text_lookup_getstr = "c_text_lookup_getstr"(lookup: Handler, lookup_val: *const c_char, out: *mut *const c_char) -> bool;
    fn config_create = "c_config_create"(file: *const c_char) -> Handler;
    fn config_open = "c_config_open"(config: *mut Handler, file: *const c_char, open_type: c_int) -> c_int;
    fn config_open_string = "c_config_open_string"(config: *mut Handler, text: *const c_char) -> c_int;
    fn config_save = "c_config_save"(config: Handler) -> c_int;
    fn config_save_safe = "c_config_save_safe"(config: Handler, temp_ext: *const c_char, backup_ext: *const c_char) -> c_int;
    fn config_close = "c_config_close"(config: Handler);
    fn config_num_sections = "c_config_num_sections"(config: Handler) -> usize;
    fn config_get_section = "c_config_get_section"(config: Handler, idx: usize) -> *const c_char;
    fn config_set_string = "c_config_set_string"(config: Handler, section: *const c_char, name: *const c_char, value: *const c_char);
    fn config_set_int = "c_config_set_int"(config: Handler, section: *const c_char, name: *const c_char, value: i64);
    fn config_set_uint = "c_config_set_uint"(config: Handler, section: *const c_char, name: *const c_char, value: u64);
    fn config_set_bool = "c_config_set_bool"(config: Handler, section: *const c_char, name: *const c_char, value: bool);
    fn config_set_double = "c_config_set_double"(config: Handler, section: *const c_char, name: *const c_char, value: f64);
    fn config_get_string = "c_config_get_string"(config: Handler, section: *const c_char, name: *const c_char) -> *const c_char;
    fn config_get_int = "c_config_get_int"(config: Handler, section: *const c_char, name: *const c_char) -> i64;
    fn config_get_uint = "c_config_get_uint"(config: Handler, section: *const c_char, name: *const c_char) -> u64;
    fn config_get_bool = "c_config_get_bool"(config: Handler, section: *const c_char, name: *const c_char) -> bool;
    fn config_get_double = "c_config_get_double"(config: Handler, section: *const c_char, name: *const c_char) -> f64;
    fn config_remove_value = "c_config_remove_value"(config: Handler, section: *const c_char, name: *const c_char) -> bool;
    fn config_open_defaults = "c_config_open_defaults"(config: Handler, file: *const c_char) -> c_int;
    fn config_set_default_string = "c_config_set_default_string"(config: Handler, section: *const c_char, name: *const c_char, value: *const c_char);
    fn config_set_default_int = "c_config_set_default_int"(config: Handler, section: *const c_char, name: *const c_char, value: i64);
    fn config_set_default_uint = "c_config_set_default_uint"(config: Handler, section: *const c_char, name: *const c_char, value: u64);
    fn config_set_default_bool = "c_config_set_default_bool"(config: Handler, section: *const c_char, name: *const c_char, value: bool);
    fn config_set_default_double = "c_config_set_default_double"(config: Handler, section: *const c_char, name: *const c_char, value: f64);
    fn config_get_default_string = "c_config_get_default_string"(config: Handler, section: *const c_char, name: *const c_char) -> *const c_char;
    fn config_get_default_int = "c_config_get_default_int"(config: Handler, section: *const c_char, name: *const c_char) -> i64;
    fn config_get_default_uint = "c_config_get_default_uint"(config: Handler, section: *const c_char, name: *const c_char) -> u64;
    fn config_get_default_bool = "c_config_get_default_bool"(config: Handler, section: *const c_char, name: *const c_char) -> bool;
    fn config_get_default_double = "c_config_get_default_double"(config: Handler, section: *const c_char, name: *const c_char) -> f64;
    fn config_has_user_value = "c_config_has_user_value"(config: Handler, section: *const c_char, name: *const c_char) -> bool;
    fn config_has_default_value = "c_config_has_default_value"(config: Handler, section: *const c_char, name: *const c_char) -> bool;
    fn calldata_get_data = "c_calldata_get_data"(data: *const CallData, name: *const c_char, out: *mut c_void, size: usize) -> bool;
    fn calldata_set_data = "c_calldata_set_data"(data: *mut CallData, name: *const c_char, data: *const c_void, new_size: usize);
    fn calldata_get_string = "c_calldata_get_string"(data: *const CallData, name: *const c_char, text: *mut *const c_char) -> bool;
    fn proc_handler_create = "c_proc_handler_create"() -> Handler;
    fn proc_handler_destroy = "c_proc_handler_destroy"(handler: Handler);
    fn proc_handler_add = "c_proc_handler_add"(handler: Handler, decl_string: *const c_char, proc: Option<Function>, data: *mut c_void);
    fn proc_handler_call = "c_proc_handler_call"(handler: Handler, name: *const c_char, params: *mut CallData) -> bool;
    fn signal_handler_create = "c_signal_handler_create"() -> Handler;
    fn signal_handler_destroy = "c_signal_handler_destroy"(handler: Handler);
    fn signal_handler_add = "c_signal_handler_add"(handler: Handler, signal_decl: *const c_char) -> bool;
    fn signal_handler_connect = "c_signal_handler_connect"(handler: Handler, signal: *const c_char, callback: Option<Function>, data: *mut c_void);
    fn signal_handler_connect_ref = "c_signal_handler_connect_ref"(handler: Handler, signal: *const c_char, callback: Option<Function>, data: *mut c_void);
    fn signal_handler_disconnect = "c_signal_handler_disconnect"(handler: Handler, signal: *const c_char, callback: Option<Function>, data: *mut c_void);
    fn signal_handler_connect_global = "c_signal_handler_connect_global"(handler: Handler, callback: Option<GlobalFunction>, data: *mut c_void);
    fn signal_handler_disconnect_global = "c_signal_handler_disconnect_global"(handler: Handler, callback: Option<GlobalFunction>, data: *mut c_void);
    fn signal_handler_remove_current = "c_signal_handler_remove_current"();
    fn signal_handler_signal = "c_signal_handler_signal"(handler: Handler, signal: *const c_char, params: *mut CallData);
    fn array_output_serializer_init = "c_array_output_serializer_init"(s: *mut Serializer, data: *mut ArrayOutput);
    fn array_output_serializer_free = "c_array_output_serializer_free"(data: *mut ArrayOutput);
    fn array_output_serializer_reset = "c_array_output_serializer_reset"(data: *mut ArrayOutput);
    fn file_input_serializer_init = "c_file_input_serializer_init"(s: *mut Serializer, path: *const c_char) -> bool;
    fn file_input_serializer_free = "c_file_input_serializer_free"(s: *mut Serializer);
    fn file_output_serializer_init = "c_file_output_serializer_init"(s: *mut Serializer, path: *const c_char) -> bool;
    fn file_output_serializer_init_safe = "c_file_output_serializer_init_safe"(s: *mut Serializer, path: *const c_char, temp_ext: *const c_char) -> bool;
    fn file_output_serializer_free = "c_file_output_serializer_free"(s: *mut Serializer);
    fn buffered_file_serializer_init_defaults = "c_buffered_file_serializer_init_defaults"(s: *mut Serializer, path: *const c_char) -> bool;
    fn buffered_file_serializer_init = "c_buffered_file_serializer_init"(s: *mut Serializer, path: *const c_char, max_bufsize: usize, chunk_size: usize) -> bool;
    fn buffered_file_serializer_free = "c_buffered_file_serializer_free"(s: *mut Serializer);
    fn os_task_queue_create = "c_os_task_queue_create"() -> Handler;
    fn os_task_queue_queue_task = "c_os_task_queue_queue_task"(tt: Handler, task: Option<Task>, param: *mut c_void) -> bool;
    fn os_task_queue_destroy = "c_os_task_queue_destroy"(tt: Handler);
    fn os_task_queue_wait = "c_os_task_queue_wait"(tt: Handler) -> bool;
    fn os_task_queue_inside = "c_os_task_queue_inside"(tt: Handler) -> bool;
    fn cf_literal_to_str = "c_cf_literal_to_str"(literal: *const c_char, count: usize) -> *mut c_char;
    fn dump_parse = "c_dump_parse"(text: *const c_char, file: *const c_char, include_dir: *const c_char) -> *mut c_char;
    fn dump_decl = "c_dump_decl"(text: *const c_char) -> *mut c_char;
    fn dump_tokens = "c_dump_tokens"(text: *const c_char, ignore_whitespace: bool) -> *mut c_char;
}

extern "C" {
    fn take_log(size: *mut usize) -> *const c_char;
}

/// What this thread logged since the last call.
fn log() -> String {
    let mut size = 0;
    // SAFETY: the text belongs to this thread and has this size.
    let text = unsafe { slice::from_raw_parts(take_log(&mut size).cast::<u8>(), size) };
    String::from_utf8_lossy(text).into_owned()
}

/// Evaluates an expression with the Rust and then the C functions, and compares the
/// results and what was logged.
macro_rules! compare {
    ($input:expr, $api:ident => $body:expr) => {{
        log();
        // SAFETY: the test passes valid arguments.
        #[allow(unused_unsafe)]
        let from_rust = unsafe {
            use rust as $api;
            ($body, log())
        };
        // SAFETY: as above.
        #[allow(unused_unsafe)]
        let from_c = unsafe {
            use c as $api;
            ($body, log())
        };
        if from_rust != from_c {
            println!("input: {:?}", $input);
        }
        same(from_rust.0, from_c.0, &());
        same(from_rust.1, from_c.1, &());
    }};
}

fn cstr(text: &str) -> CString {
    CString::new(text).unwrap()
}

/// Copies a string.
///
/// # Safety
/// `text` must be null or terminated.
unsafe fn copy(text: *const c_char) -> Option<String> {
    // SAFETY: guaranteed by the caller.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned())
}

/// Takes over a string that the functions of `$api` allocated.
macro_rules! take {
    ($api:ident, $text:expr) => {{
        let text = $text;
        let copied = copy(text.cast());
        $api::bfree(text.cast());
        copied
    }};
}

/// An empty directory that is deleted at the end.
struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("libobs-rs-{}-{}", process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let path = env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> (PathBuf, CString) {
        let path = self.0.join(name);
        let text = path_text(&path);
        (path, text)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn path_text(path: &Path) -> CString {
    cstr(&path.to_str().unwrap().replace('\\', "/"))
}

#[test]
fn allocator() {
    no_leaks(|| {
        let mut random = Random(20);
        // SAFETY: valid sizes and pointers.
        unsafe {
            assert_eq!(rust::base_get_alignment(), c::base_get_alignment());
            let alignment = rust::base_get_alignment() as usize;
            for _ in 0..2000 {
                let size = 1 + random.below(5000);
                let mut data = rust::bmalloc(size).cast::<u8>();
                let mut expected = random.bytes(size);
                data.copy_from(expected.as_ptr(), size);
                for _ in 0..4 {
                    assert_eq!(data.addr() % alignment, 0);
                    let size = 1 + random.below(100_000);
                    data = rust::brealloc(data.cast(), size).cast();
                    let kept = expected.len().min(size);
                    assert_eq!(slice::from_raw_parts(data, kept), &expected[..kept]);
                    expected = random.bytes(size);
                    data.copy_from(expected.as_ptr(), size);
                }
                let copied = rust::bmemdup(data.cast(), expected.len()).cast::<u8>();
                assert_eq!(slice::from_raw_parts(copied, expected.len()), expected);
                rust::bfree(copied.cast());
                rust::bfree(data.cast());
            }
            rust::bfree(null_mut());
            let from_nothing = rust::brealloc(null_mut(), 10);
            assert!(!from_nothing.is_null());
            rust::bfree(from_nothing);
        }
    });
}

const TEXT: [&str; 16] = [
    "a", "A", "b", "B", "ab", "aB", "z", "_", " ", "\t", "\n", "\r", "é", "0", ".", ",",
];

/// The offset of a pointer into a text
fn offset<T>(start: *const T, found: *const T) -> Option<isize> {
    // SAFETY: only called with pointers into the same text.
    (!found.is_null()).then(|| unsafe { found.offset_from(start) })
}

#[test]
fn comparing_strings() {
    let mut random = Random(21);
    let wide = |text: &str| text.chars().map(|c| c as Wide).chain([0]).collect::<Vec<_>>();
    for _ in 0..50_000 {
        let (a, b, n) = (random.sequence(6, &TEXT), random.sequence(4, &TEXT), random.below(6));
        let input = (&a, &b, n);
        let (wide_a, wide_b, a, b) = (wide(&a), wide(&b), cstr(&a), cstr(&b));
        let (p, q, w, v) = (a.as_ptr(), b.as_ptr(), wide_a.as_ptr(), wide_b.as_ptr());
        let (r, s) = (
            StrRef {
                array: p,
                len: n.min(a.count_bytes()),
            },
            StrRef {
                array: q,
                len: b.count_bytes(),
            },
        );
        compare!(input, api => [
            api::astrcmpi(p, q), api::astrcmpi(p, null()), api::astrcmpi(null(), q),
            api::astrcmp_n(p, q, n), api::astrcmpi_n(p, q, n), api::astrcmpi_n(null(), q, n),
            api::wstrcmpi(w, v), api::wstrcmp_n(w, v, n), api::wstrcmpi_n(w, v, n),
            api::strref_cmp(&r, q), api::strref_cmpi(&r, q),
            api::strref_cmp_strref(&r, &s), api::strref_cmpi_strref(&r, &s),
        ].map(c_int::signum));
        compare!(input, api => (offset(p, api::astrstri(p, q)), offset(w, api::wstrstri(w, v))));
        compare!(input, api => {
            let (mut text, mut text_w) = (a.as_bytes_with_nul().to_vec(), wide_a.clone());
            api::strdepad(text.as_mut_ptr().cast());
            api::wcsdepad(text_w.as_mut_ptr());
            // C leaves the old characters after the end.
            let end = text_w.iter().position(|&c| c == 0);
            text_w.truncate(end.unwrap());
            (copy(text.as_ptr().cast()), text_w)
        });
    }
}

#[test]
fn dynamic_strings() {
    no_leaks(|| {
        let mut random = Random(22);
        for _ in 0..3000 {
            let start = random.next();
            // The same random numbers for both, so the lengths are the same too
            compare!(start, api => {
                let mut random = Random(start);
                let mut text = Dstr { array: null_mut(), len: 0, capacity: 0 };
                let mut history = Vec::new();
                for _ in 0..12 {
                    let piece = cstr(&random.sequence(6, &TEXT));
                    let (p, len) = (piece.as_ptr(), piece.count_bytes());
                    let piece_ref = StrRef { array: p, len };
                    let mut other = Dstr { array: null_mut(), len: 0, capacity: 0 };
                    api::dstr_copy(&mut other, p);
                    let at = random.below(text.len + 1);
                    let count = random.below(text.len - at + 1);
                    let part = random.below(len + 1);
                    let operation = random.below(23);
                    match operation {
                        0 => api::dstr_copy(&mut text, p),
                        1 => api::dstr_copy_strref(&mut text, &piece_ref),
                        2 => api::dstr_ncopy(&mut text, p, part),
                        // C reads from null if the other string is empty.
                        3 if other.len != 0 => api::dstr_ncopy_dstr(&mut text, &other, random.below(8)),
                        4 | 5 => api::dstr_cat_dstr(&mut text, &other),
                        6 => api::dstr_cat_strref(&mut text, &piece_ref),
                        7 => api::dstr_ncat(&mut text, p, part),
                        8 => api::dstr_ncat_dstr(&mut text, &other, random.below(8)),
                        9 => api::dstr_insert(&mut text, at, p),
                        10 => api::dstr_insert_dstr(&mut text, at, &other),
                        // C writes past the end of the memory if there is no room left.
                        11 if text.capacity < text.len + 3 => api::dstr_insert(&mut text, at, c"!".as_ptr()),
                        11 => api::dstr_insert_ch(&mut text, at, b'!' as c_char),
                        12 => api::dstr_remove(&mut text, at, count),
                        13 => {
                            let format = random.pick(&[c"$1", c"$1-$2", c"<$3$4> $1", c"$$ $5 $", c""]);
                            api::dstr_safe_printf(&mut text, format.as_ptr(), p, c"two".as_ptr(), p, c"4".as_ptr());
                        }
                        14 => api::dstr_replace(&mut text, random.pick(&[c"a", c"ab", c"\n"]).as_ptr(), p),
                        15 => api::dstr_depad(&mut text),
                        16 if text.len != 0 => api::dstr_left(&mut other, &text, at),
                        17 if text.len != 0 => api::dstr_mid(&mut other, &text, at, count),
                        18 if text.len != 0 => api::dstr_right(&mut other, &text, at),
                        19 => api::dstr_to_upper(&mut text),
                        20 => api::dstr_to_lower(&mut text),
                        21 => {
                            let wide = api::dstr_to_wcs(&text);
                            if !wide.is_null() {
                                api::dstr_from_wcs(&mut other, wide);
                                api::bfree(wide.cast());
                            }
                        }
                        22 => {
                            api::bfree(other.array.cast());
                            api::dstr_init_copy_strref(&mut other, &piece_ref);
                        }
                        _ => {}
                    }
                    for value in [&text, &other] {
                        assert!(value.array.is_null() || value.len < value.capacity);
                        let content = (!value.array.is_null()).then(|| CStr::from_ptr(value.array).to_bytes().to_vec());
                        assert_eq!(content.as_ref().map_or(0, Vec::len), value.len, "after {operation}");
                        // Whether an empty string has memory makes no difference to users.
                        history.push((operation, content.unwrap_or_default()));
                    }
                    api::bfree(other.array.cast());
                }
                api::bfree(text.array.cast());
                history
            });
        }
        for text in ["", "a", "a,b", ",a,,b,", ",,", "no separator"] {
            for include_empty in [false, true] {
                compare!(text, api => {
                    let text = cstr(text);
                    let list = api::strlist_split(text.as_ptr(), b',' as c_char, include_empty);
                    let items: Vec<_> = (0..).map_while(|i| copy(*list.add(i))).collect();
                    api::strlist_free(list);
                    items
                });
            }
        }
    });
}

#[test]
fn inserting_characters() {
    no_leaks(|| {
        let mut text = Dstr {
            array: null_mut(),
            len: 0,
            capacity: 0,
        };
        // SAFETY: valid string.
        unsafe {
            for i in 0..1000 {
                rust::dstr_insert_ch(&mut text, i / 2, b'a' as c_char);
                assert!(text.capacity > text.len);
            }
            assert_eq!(copy(text.array).unwrap(), "a".repeat(1000));
            rust::bfree(text.array.cast());
        }
    });
}

#[test]
fn numbers() {
    let mut random = Random(23);
    for _ in 0..200_000 {
        let text = random.sequence(
            8,
            &["0", "1", "9", "a", "F", "x", "0x", ".", "e", "E", "f", "+", "-", " "],
        );
        let c_text = cstr(&text);
        let p = c_text.as_ptr();
        // Length 0 means the whole text. C reads past the length after a sign.
        let len = if text.starts_with(['+', '-']) {
            0
        } else {
            random.below(text.len() + 1)
        };
        compare!((&text, len), api => (
            api::valid_int_str(p, 0), api::valid_int_str(p, len),
            api::valid_float_str(p, 0), api::valid_float_str(p, len),
        ));
    }
}

#[test]
fn base_tokens() {
    no_leaks(|| {
        let mut random = Random(24);
        for _ in 0..50_000 {
            let pieces = [
                "a", "Zz", "_", "12", "3", " ", "  ", "\t", "\n", "\r", "\r\n", "\n\r", "+", "(", "\"", "é", "\x01",
            ];
            let text = random.sequence(12, &pieces);
            let c_text = cstr(&text);
            for ignore in [false, true] {
                compare!((&text, ignore), api => take!(api, api::dump_tokens(c_text.as_ptr(), ignore)));
            }
        }
    });
}

const CODE: [&str; 52] = [
    "a",
    "foo",
    "bar",
    "x1",
    "_y",
    " ",
    " ",
    "  ",
    "\t",
    "\n",
    "\n",
    "\r\n",
    "/* c */",
    "/* a\nb */",
    "// line\n",
    "#define foo 1\n",
    "#define foo a b\n",
    "#define bar\n",
    "  #  define baz (x1 + 2)\n",
    "#define M(p, q) q p+(p)\n",
    "#define N() n\n",
    "#define LONG a \\\n b\n",
    "#undef foo\n",
    "#undef M\n",
    "#ifdef foo\n",
    "#ifndef foo\n",
    "#ifdef PREDEFINED\n",
    "#else\n",
    "#endif\n",
    "#endif\n",
    "#pragma once\n",
    "#unknown x\n",
    "#\n",
    "baz",
    "LONG",
    "M(1, 2)",
    "M((a, b), \"x\")",
    "N()",
    "\"str\"",
    "\"a\\\"b\"",
    "'c'",
    "\"a\\\nb\"",
    "1",
    "2.5",
    ".5f",
    "0x1F",
    "(",
    ")",
    ",",
    ";",
    "{",
    "}",
];

#[test]
fn preprocessor() {
    no_leaks(|| {
        let mut random = Random(25);
        for _ in 0..60_000 {
            // C reads past the end after some constructs.
            let text = random.sequence(24, &CODE) + "\n \n";
            let c_text = cstr(&text);
            compare!(&text, api => {
                take!(api, api::dump_parse(c_text.as_ptr(), c"test.effect".as_ptr(), null()))
            });
        }
        // SAFETY: valid text. The mark leaves out the end of the definition, see dump.h.
        let used = unsafe { take!(rust, rust::dump_parse(c"!PREDEFINED a\n".as_ptr(), null(), null())) };
        let used = used.unwrap();
        let (_, preprocessed) = used.split_once("preprocessed").unwrap();
        assert!(
            !preprocessed.contains("PREDEFINED") && preprocessed.contains("[a]"),
            "{used}"
        );
        for text in [
            "",
            " ",
            "a",
            "/* open",
            "\"open",
            "#",
            "#define",
            "#ifdef",
            "a\\\nb c",
            "\u{feff}a\n",
        ] {
            let c_text = cstr(text);
            compare!(text, api => take!(api, api::dump_parse(c_text.as_ptr(), null(), null())));
        }
    });
}

#[test]
fn includes() {
    no_leaks(|| {
        let directory = Directory::new();
        let nested = directory.0.join("system");
        fs::create_dir(&nested).unwrap();
        fs::write(directory.0.join("one.h"), "#define ONE 1\nfloat one = ONE;\n").unwrap();
        fs::write(
            directory.0.join("two.h"),
            "#include \"one.h\"\nint two;\n#ifdef abc\nabc\n#endif\n",
        )
        .unwrap();
        fs::write(nested.join("three.h"), "int three; abc ONE\n").unwrap();
        let (_, main) = directory.file("main.effect");
        let nested = path_text(&nested);
        fs::write(directory.0.join("wrong.h"), "int four;\n\n  foo 5;\n").unwrap();
        // SAFETY: valid text. C loses the position of errors in included files.
        let wrong = unsafe {
            take!(
                rust,
                rust::dump_parse(c"#include \"wrong.h\"\n".as_ptr(), main.as_ptr(), null())
            )
        };
        let wrong = wrong.unwrap();
        assert!(wrong.contains("wrong.h (3, 7): Expected 'name'"), "{wrong}");
        // SAFETY: valid text. C adds the rest of the file to the message.
        let missing = unsafe {
            take!(
                rust,
                rust::dump_parse(c"#include \"no.h\"\na\n".as_ptr(), main.as_ptr(), null())
            )
        };
        let missing = missing.unwrap();
        assert!(
            missing.contains("(1, 10): Could not open file '\"no.h\"'\n"),
            "{missing}"
        );

        let mut random = Random(26);
        let pieces = [
            "#include \"one.h\"\n",
            "#include \"two.h\"\n",
            "#include <three.h>\n",
            "#define abc xyz\n",
            "#undef abc\n",
            "abc ",
            "ONE ",
            "#ifdef ONE\n",
            "#endif\n",
            "#include one\n",
        ];
        for _ in 0..3000 {
            let text = random.sequence(12, &pieces) + "\n \n";
            let c_text = cstr(&text);
            compare!(&text, api => {
                take!(api, api::dump_parse(c_text.as_ptr(), main.as_ptr(), nested.as_ptr()))
            });
        }
    });
}

#[test]
fn literals() {
    no_leaks(|| {
        let mut random = Random(27);
        let pieces = [
            "a", "\\n", "\\\\", "\\\"", "\\x41", "\\101", "\\0", "\\t", "\\q", "\\u0041", "'", "é", "\\xZ",
        ];
        for _ in 0..50_000 {
            let quote = random.pick(&["\"", "'", ""]);
            let text = format!("{quote}{}{quote}", random.sequence(6, &pieces));
            let c_text = cstr(&text);
            for len in [0, text.len()] {
                compare!((&text, len), api => take!(api, api::cf_literal_to_str(c_text.as_ptr(), len)));
            }
        }
        for text in ["", "\"", "'", "a", "ab", "\"a"] {
            let c_text = cstr(text);
            compare!(text, api => take!(api, api::cf_literal_to_str(c_text.as_ptr(), 0)));
        }
    });
}

#[test]
fn text_lookup() {
    no_leaks(|| {
        let directory = Directory::new();
        let (path, c_path) = directory.file("en-US.ini");
        let (more_path, more) = directory.file("de-DE.ini");
        let mut random = Random(28);
        let pieces = [
            "A=\"one\"\n",
            "A=\"two\"\n",
            "b.C=\"line\\nbreak \\\"quoted\\\" \\\\\"\n",
            "Key=plain\n",
            "# comment\n",
            "\n",
            "A",
            "=",
            "\"x\"",
            " ",
            "D = \"spaces\" \n",
            "\\",
            "E=\"tab\\t\"\r\n",
            "A.B.C=\"ä\"\n",
        ];
        for i in 0..3000 {
            let (text, extra) = (random.sequence(12, &pieces), random.sequence(6, &pieces));
            let start = if i % 7 == 0 { "\u{feff}" } else { "" };
            fs::write(&path, format!("{start}{text}")).unwrap();
            fs::write(&more_path, &extra).unwrap();
            compare!((&text, &extra), api => {
                'result: {
                let lookup = api::text_lookup_create(c_path.as_ptr());
                let created = !lookup.is_null();
                if !created {
                    break 'result (false, false, Default::default());
                }
                let added = api::text_lookup_add(lookup, more.as_ptr());
                let found = [c"A", c"a", c"b.C", c"Key", c"D", c"E", c"A.B.C", c"A.B", c"", c"x"].map(|name| {
                    let mut out = null();
                    (api::text_lookup_getstr(lookup, name.as_ptr(), &mut out), copy(out))
                });
                api::text_lookup_destroy(lookup);
                (true, added, found)
                }
            });
        }
        compare!("missing file", api => api::text_lookup_create(c"/does/not/exist".as_ptr()).is_null());
    });
}

#[test]
fn configuration() {
    const SECTIONS: [&CStr; 4] = [c"General", c"general", c"Video", c"empty one"];
    const NAMES: [&CStr; 5] = [c"Name", c"name", c"Width", c"x=y", c"Pfad"];
    const VALUES: [&CStr; 14] = [
        c"",
        c"text",
        c"1",
        c"-5",
        c"0x1F",
        c"1.5",
        c"1e3",
        c"true",
        c"TRUE",
        c"false",
        c" padded ",
        c"two\nlines\r",
        c"back\\slash \\n",
        c"99999999999999999999",
    ];
    no_leaks(|| {
        let directory = Directory::new();
        let mut random = Random(29);
        let pieces = [
            "[General]\n",
            "[Video]\n",
            "[ Audio ]\r\n",
            "[open\n",
            "Name=1\n",
            "Name = text # no comment\n",
            "Width=1920\r\n",
            "# comment\n",
            "; other\n",
            "Empty=\n",
            "=value\n",
            "no equals\n",
            "\n",
            " ",
            "Path=C:\\\\dir\\nnext\\r\n",
            "x",
            "[]\n",
            "[General] trailing\n",
        ];
        for _ in 0..2500 {
            let start = random.next();
            compare!(start, api => {
                let mut random = Random(start);
                let (path, c_path) = directory.file("test.ini");
                let _ = fs::remove_file(&path);
                let text = random.sequence(14, &pieces);
                let mut config = null_mut();
                let mut history = vec![text.clone()];
                let has_file = random.below(3) != 0;
                if has_file && random.below(3) == 0 {
                    config = api::config_create(c_path.as_ptr());
                } else if !has_file {
                    let text = cstr(&text);
                    history.push(api::config_open_string(&mut config, text.as_ptr()).to_string());
                } else {
                    fs::write(&path, &text).unwrap();
                    history.push(api::config_open(&mut config, c_path.as_ptr(), random.below(2) as c_int).to_string());
                }
                assert!(!config.is_null());
                for _ in 0..random.below(25) {
                    let section = random.pick(&SECTIONS).as_ptr();
                    let name = random.pick(&NAMES).as_ptr();
                    let value = random.pick(&VALUES).as_ptr();
                    let number = random.next() as i64 >> random.below(64);
                    match random.below(14) {
                        0 | 1 => api::config_set_string(config, section, name, value),
                        2 => api::config_set_int(config, section, name, number),
                        3 => api::config_set_uint(config, section, name, number as u64),
                        4 => api::config_set_bool(config, section, name, number & 1 == 0),
                        5 => api::config_set_double(config, section, name, number as f64 / 1000.0),
                        6 | 7 => api::config_set_default_string(config, section, name, value),
                        8 => api::config_set_default_int(config, section, name, number),
                        9 => api::config_set_default_uint(config, section, name, number as u64),
                        10 => api::config_set_default_bool(config, section, name, number & 1 == 0),
                        11 => api::config_set_default_double(config, section, name, number as f64 / 1000.0),
                        _ => history.push(api::config_remove_value(config, section, name).to_string()),
                    }
                }
                let sections = api::config_num_sections(config);
                for index in 0..=sections {
                    history.push(format!("{:?}", copy(api::config_get_section(config, index))));
                }
                for (section, name) in SECTIONS.iter().flat_map(|section| NAMES.map(|name| (section.as_ptr(), name.as_ptr()))) {
                    history.push(format!(
                        "{:?}",
                        (
                            copy(api::config_get_string(config, section, name)),
                            api::config_get_int(config, section, name),
                            api::config_get_uint(config, section, name),
                            api::config_get_bool(config, section, name),
                            api::config_get_double(config, section, name).to_bits(),
                            copy(api::config_get_default_string(config, section, name)),
                            api::config_get_default_int(config, section, name),
                            api::config_get_default_uint(config, section, name),
                            api::config_get_default_bool(config, section, name),
                            api::config_get_default_double(config, section, name).to_bits(),
                            api::config_has_user_value(config, section, name),
                            api::config_has_default_value(config, section, name),
                        )
                    ));
                }
                let backup = if random.below(2) == 0 { c"bak".as_ptr() } else { null() };
                history.push(if !has_file || random.below(2) == 0 {
                    api::config_save(config).to_string()
                } else {
                    api::config_save_safe(config, c"tmp".as_ptr(), backup).to_string()
                });
                api::config_close(config);
                let mut files = BTreeMap::new();
                for entry in fs::read_dir(&directory.0).unwrap() {
                    let entry = entry.unwrap();
                    files.insert(entry.file_name(), String::from_utf8(fs::read(entry.path()).unwrap()).unwrap());
                    fs::remove_file(entry.path()).unwrap();
                }
                (history, files)
            });
        }
        compare!("defaults", api => {
            let (path, c_path) = directory.file("defaults.ini");
            fs::write(&path, "[A]\nx=1\n").unwrap();
            let config = api::config_create(directory.file("other.ini").1.as_ptr());
            let results = [
                api::config_open_defaults(config, c_path.as_ptr()),
                api::config_open_defaults(config, c"/does/not/exist".as_ptr()),
                api::config_get_int(config, c"A".as_ptr(), c"x".as_ptr()) as c_int,
                api::config_open(&mut null_mut(), c"/does/not/exist".as_ptr(), 0),
            ];
            api::config_close(config);
            results
        });
    });
}

#[test]
fn call_data() {
    no_leaks(|| {
        let mut random = Random(30);
        for _ in 0..10_000 {
            let start = random.next();
            compare!(start, api => {
                let mut random = Random(start);
                // The room on the stack that callers use
                let mut memory = [0_usize; 16];
                let fixed = random.below(3) == 0;
                let mut data = CallData { stack: null_mut(), size: 0, capacity: 0, fixed };
                if fixed {
                    data.stack = memory.as_mut_ptr().cast();
                    data.size = size_of::<usize>();
                    data.capacity = size_of_val(&memory);
                }
                let mut history = Vec::new();
                for _ in 0..random.below(16) {
                    let name = random.pick(&[c"a", c"source", c"enabled", c"a long parameter name", c""]).as_ptr();
                    let len = random.below(40);
                    let value = random.bytes(len);
                    let len = value.len();
                    let mut out = [0_u8; 40];
                    if random.below(2) == 0 {
                        api::calldata_set_data(&mut data, name, value.as_ptr().cast(), len);
                    }
                    let found = api::calldata_get_data(&data, name, out.as_mut_ptr().cast(), len);
                    let mut text = null();
                    let has_text = api::calldata_get_string(&data, name, &mut text);
                    let text_at = (has_text && !text.is_null()).then(|| offset(data.stack.cast(), text));
                    let content = if data.stack.is_null() { &[] } else { slice::from_raw_parts(data.stack, data.size) };
                    history.push((found, out, has_text, text_at, data.size, data.capacity, content.to_vec()));
                }
                if !fixed {
                    api::bfree(data.stack.cast());
                }
                history
            });
        }
    });
}

#[test]
fn declarations() {
    no_leaks(|| {
        let mut random = Random(31);
        let pieces = [
            "int ", "float ", "bool ", "ptr ", "string ", "void ", "in ", "out ", "in out ", "a", "b", "source",
            "return", "(", ")", ",", ", ", " ", "1", "\"x\"", "*",
        ];
        for i in 0..100_000 {
            let kind = random.pick(&["void", "int", "ptr", "string", "bool", "float", "wrong"]);
            let name = random.pick(&["name", "do_it", "int", "return", "void"]);
            let rest = if i % 4 == 0 {
                random.sequence(12, &pieces)
            } else {
                let params: Vec<_> = (0..random.below(4))
                    .map(|_| {
                        let flags = random.pick(&["", "in ", "out ", "in out ", "out out "]);
                        let kind = random.pick(&["int", "ptr", "string", "void", "x"]);
                        format!("{flags}{kind} {}", random.pick(&["a", "b", "c", "return", ""]))
                    })
                    .collect();
                format!("({})", params.join(", "))
            };
            let text = format!("{kind} {name}{rest}");
            let c_text = cstr(&text);
            compare!(&text, api => take!(api, api::dump_decl(c_text.as_ptr())));
        }
        // The C version crashes without a name.
        for text in [
            "",
            "1 name()",
            "void",
            "void (",
            "void ()",
            "int 5()",
            "void ,(int a)",
            "(",
            "\"",
        ] {
            let c_text = cstr(text);
            // SAFETY: valid text.
            unsafe { assert!(take!(rust, rust::dump_decl(c_text.as_ptr())).unwrap().starts_with("0 ")) };
        }
    });
}

thread_local!(static CALLS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) });

fn record(value: usize) {
    CALLS.with_borrow_mut(|calls| calls.push(value));
}

unsafe extern "C" fn on_call(data: *mut c_void, _: *mut CallData) {
    record(data.addr());
}

unsafe extern "C" fn on_other_call(data: *mut c_void, _: *mut CallData) {
    record(data.addr() + 1000);
}

unsafe extern "C" fn on_any_signal(data: *mut c_void, signal: *const c_char, _: *mut CallData) {
    // SAFETY: the signal's name.
    record(data.addr() + 2000 + unsafe { *signal } as usize * 100);
}

fn data(value: usize) -> *mut c_void {
    std::ptr::without_provenance_mut(value)
}

#[test]
fn procedures() {
    no_leaks(|| {
        compare!((), api => {
            let handler = api::proc_handler_create();
            for (declaration, value) in [
                (c"void first(int a)", 1), (c"ptr second()", 2), (c"void first()", 3), (c"invalid", 4), (c"void second", 5),
            ] {
                api::proc_handler_add(handler, declaration.as_ptr(), Some(on_call), data(value));
            }
            let called = [c"first", c"second", c"third", c""].map(|name| {
                api::proc_handler_call(handler, name.as_ptr(), null_mut())
            });
            api::proc_handler_destroy(handler);
            (called, CALLS.take())
        });
    });
}

#[test]
fn signals() {
    no_leaks(|| {
        let mut random = Random(32);
        for _ in 0..10_000 {
            let start = random.next();
            compare!(start, api => {
                let mut random = Random(start);
                let handler = api::signal_handler_create();
                for name in [c"void a(ptr x)", c"void b()", c"void a()", c"wrong"] {
                    record(usize::from(api::signal_handler_add(handler, name.as_ptr())));
                }
                // C compares the padding of these entries, so it may connect them twice and
                // fail to disconnect them.
                for value in 0..random.below(3) {
                    api::signal_handler_connect_global(handler, Some(on_any_signal), data(value));
                }
                for _ in 0..30 {
                    let signal = random.pick(&[c"a", c"b", c"missing"]).as_ptr();
                    let function = Some(random.pick(&[on_call as Function, on_other_call]));
                    let value = data(random.below(3));
                    match random.below(6) {
                        0 | 1 => api::signal_handler_connect(handler, signal, function, value),
                        2 => api::signal_handler_disconnect(handler, signal, function, value),
                        _ => api::signal_handler_signal(handler, signal, null_mut()),
                    }
                    record(usize::MAX);
                }
                api::signal_handler_destroy(handler);
                CALLS.take()
            });
        }
    });
}

/// What a callback does besides recording that it was called
#[derive(Clone, Copy, Debug)]
enum Action {
    Nothing,
    RemoveCurrent,
    DisconnectSelf,
    DisconnectNext,
    ConnectNext,
    SignalOther,
}

struct Actor {
    handler: Handler,
    number: usize,
    action: Action,
    next: Cell<*mut c_void>,
}

macro_rules! actor_callback {
    ($name:ident, $api:ident) => {
        unsafe extern "C" fn $name(actor: *mut c_void, _: *mut CallData) {
            use $api as api;
            // SAFETY: the test keeps the handler and actors alive.
            unsafe {
                let this = &*actor.cast::<Actor>();
                record(this.number);
                let name = c"a".as_ptr();
                match this.action {
                    Action::Nothing => {}
                    Action::RemoveCurrent => api::signal_handler_remove_current(),
                    Action::DisconnectSelf => api::signal_handler_disconnect(this.handler, name, Some($name), actor),
                    Action::DisconnectNext => {
                        api::signal_handler_disconnect(this.handler, name, Some($name), this.next.get())
                    }
                    Action::ConnectNext => {
                        api::signal_handler_connect(this.handler, name, Some($name), this.next.get())
                    }
                    Action::SignalOther => api::signal_handler_signal(this.handler, c"b".as_ptr(), null_mut()),
                }
            }
        }
    };
}
actor_callback!(rust_actor, rust);
actor_callback!(c_actor, c);

#[test]
fn signals_that_change_while_running() {
    macro_rules! scenario {
        ($api:ident, $callback:ident, $actions:expr) => {{
            let handler = $api::signal_handler_create();
            for signal in [c"void a()", c"void b()"] {
                $api::signal_handler_add(handler, signal.as_ptr());
            }
            $api::signal_handler_connect(handler, c"b".as_ptr(), Some(on_call), data(500));
            let actors: Vec<Actor> = $actions
                .iter()
                .enumerate()
                .map(|(number, &action)| Actor {
                    handler,
                    number,
                    action,
                    next: Cell::new(null_mut()),
                })
                .collect();
            let pointer = |i: usize| (&raw const actors[i % actors.len()]).cast_mut().cast::<c_void>();
            for (i, actor) in actors.iter().enumerate() {
                actor.next.set(pointer(i + 1));
                // The last one is only connected by the one before it.
                if i + 1 != actors.len() {
                    if i % 2 == 0 {
                        $api::signal_handler_connect(handler, c"a".as_ptr(), Some($callback), pointer(i));
                    } else {
                        $api::signal_handler_connect_ref(handler, c"a".as_ptr(), Some($callback), pointer(i));
                    }
                }
            }
            for _ in 0..3 {
                $api::signal_handler_signal(handler, c"a".as_ptr(), null_mut());
                record(usize::MAX);
            }
            for i in 0..actors.len() {
                $api::signal_handler_disconnect(handler, c"a".as_ptr(), Some($callback), pointer(i));
            }
            $api::signal_handler_signal(handler, c"a".as_ptr(), null_mut());
            $api::signal_handler_destroy(handler);
            CALLS.take()
        }};
    }
    no_leaks(|| {
        let mut random = Random(33);
        for _ in 0..10_000 {
            let actions: [Action; 5] = std::array::from_fn(|_| {
                random.pick(&[
                    Action::Nothing,
                    Action::RemoveCurrent,
                    Action::DisconnectSelf,
                    Action::DisconnectNext,
                    Action::ConnectNext,
                    Action::SignalOther,
                ])
            });
            // SAFETY: the actors outlive their connections.
            let (from_rust, from_c) = unsafe { (scenario!(rust, rust_actor, actions), scenario!(c, c_actor, actions)) };
            same(from_rust, from_c, &actions);
        }
    });
}

/// Cases that go wrong in C, see `rust/PORTING.md`.
#[test]
fn nested_signals() {
    struct State {
        handler: Handler,
        depth: Cell<usize>,
    }
    unsafe extern "C" fn first(state: *mut c_void, _: *mut CallData) {
        // SAFETY: the test keeps it alive.
        let this = unsafe { &*state.cast::<State>() };
        record(1);
        if this.depth.replace(1) == 0 {
            // SAFETY: valid handler.
            unsafe { rust::signal_handler_signal(this.handler, c"a".as_ptr(), null_mut()) };
            // Still refers to this callback, not to the one that ran last
            // SAFETY: called from a callback.
            unsafe { rust::signal_handler_remove_current() };
        }
    }
    unsafe extern "C" fn once(state: *mut c_void, _: *const c_char, _: *mut CallData) {
        // SAFETY: the test keeps it alive.
        let this = unsafe { &*state.cast::<State>() };
        record(3);
        // SAFETY: valid handler.
        unsafe { rust::signal_handler_disconnect_global(this.handler, Some(once), state) };
    }
    no_leaks(|| {
        // SAFETY: valid arguments.
        unsafe {
            let handler = rust::signal_handler_create();
            rust::signal_handler_add(handler, c"void a()".as_ptr());
            let state = State {
                handler,
                depth: Cell::new(0),
            };
            let pointer = (&raw const state).cast_mut().cast();
            rust::signal_handler_connect(handler, c"a".as_ptr(), Some(first), pointer);
            rust::signal_handler_connect(handler, c"a".as_ptr(), Some(on_call), data(2));
            rust::signal_handler_connect_global(handler, Some(once), pointer);
            rust::signal_handler_signal(handler, c"a".as_ptr(), null_mut());
            assert_eq!(CALLS.take(), [1, 1, 2, 3, 2]);
            rust::signal_handler_signal(handler, c"a".as_ptr(), null_mut());
            assert_eq!(CALLS.take(), [2]);
            rust::signal_handler_destroy(handler);
        }
    });
}

#[test]
fn global_signals() {
    no_leaks(|| {
        // SAFETY: valid arguments.
        unsafe {
            let handler = rust::signal_handler_create();
            rust::signal_handler_add(handler, c"void a()".as_ptr());
            let signal = || {
                rust::signal_handler_signal(handler, c"a".as_ptr(), null_mut());
                rust::signal_handler_signal(handler, c"missing".as_ptr(), null_mut());
                CALLS.take()
            };
            for value in [1, 2, 1, 3] {
                rust::signal_handler_connect_global(handler, Some(on_any_signal), data(value));
            }
            assert_eq!(signal(), [11701, 11702, 11703]);
            rust::signal_handler_disconnect_global(handler, Some(on_any_signal), data(2));
            rust::signal_handler_disconnect_global(handler, Some(on_any_signal), data(4));
            assert_eq!(signal(), [11701, 11703]);
            rust::signal_handler_destroy(handler);
        }
    });
}

/// A callback that keeps the handler alive outlives `signal_handler_destroy`, and once
/// `signal_handler_disconnect` returns, no other thread is inside the callback.
#[test]
fn signals_between_threads() {
    static CONNECTED: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];
    static CALLED: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn callback(index: *mut c_void, _: *mut CallData) {
        assert!(
            CONNECTED[index.addr()].load(Ordering::SeqCst),
            "called after disconnecting"
        );
        CALLED.fetch_add(1, Ordering::Relaxed);
    }
    no_leaks(|| {
        // SAFETY: valid arguments; the handler exists until the last hold is released.
        unsafe {
            let handler = rust::signal_handler_create();
            rust::signal_handler_add(handler, c"void a()".as_ptr());
            let address = handler.expose_provenance();
            thread::scope(|scope| {
                for (index, connected) in CONNECTED.iter().enumerate() {
                    scope.spawn(move || {
                        let handler: Handler = std::ptr::with_exposed_provenance_mut(address);
                        for round in 0..3000 {
                            connected.store(true, Ordering::SeqCst);
                            rust::signal_handler_connect_ref(handler, c"a".as_ptr(), Some(callback), data(index));
                            rust::signal_handler_signal(handler, c"a".as_ptr(), null_mut());
                            let name = cstr(&format!("void s{index}_{}()", round % 50));
                            rust::signal_handler_add(handler, name.as_ptr());
                            rust::signal_handler_disconnect(handler, c"a".as_ptr(), Some(callback), data(index));
                            connected.store(false, Ordering::SeqCst);
                        }
                    });
                }
            });
            assert!(CALLED.load(Ordering::Relaxed) >= 12_000);
            CONNECTED[0].store(true, Ordering::SeqCst);
            rust::signal_handler_connect_ref(handler, c"a".as_ptr(), Some(callback), data(0));
            rust::signal_handler_destroy(handler);
            rust::signal_handler_signal(handler, c"a".as_ptr(), null_mut());
            rust::signal_handler_disconnect(handler, c"a".as_ptr(), Some(callback), data(0));
        }
    });
}

fn serializer() -> Serializer {
    Serializer {
        data: null_mut(),
        read: None,
        write: None,
        seek: None,
        get_pos: None,
    }
}

/// Random writes and seeks through the interface. Returns what the calls returned.
///
/// # Safety
/// `s` must be a valid output.
unsafe fn drive(s: &Serializer, random: &mut Random, end_offsets: &[i64], largest: usize) -> Vec<i64> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let mut results = Vec::new();
        for _ in 0..random.below(40) {
            if random.below(3) != 0 {
                let len = random.below(largest);
                let bytes = random.bytes(len);
                results.push(s.write.unwrap()(s.data, bytes.as_ptr().cast(), len) as i64);
            } else {
                let position = s.get_pos.unwrap()(s.data);
                let (offset, origin) = match random.below(3) {
                    0 => (random.below(position as usize + 1) as i64, 0),
                    1 => (-(random.below(position.min(20) as usize + 1) as i64), 1),
                    _ => (random.pick(end_offsets), 2),
                };
                results.push(s.seek.unwrap()(s.data, offset, origin));
            }
            results.push(s.get_pos.unwrap()(s.data));
        }
        results
    }
}

#[test]
fn serializing_to_memory() {
    no_leaks(|| {
        let mut random = Random(34);
        for _ in 0..5000 {
            let start = random.next();
            compare!(start, api => {
                let mut random = Random(start);
                let (mut s, mut output) = (serializer(), ArrayOutput { bytes: null_mut(), len: 0, capacity: 0, position: 0 });
                api::array_output_serializer_init(&mut s, &mut output);
                // Seeking within what is there; positions are those of the size.
                let mut results = Vec::new();
                for _ in 0..30 {
                    if random.below(3) != 0 {
                        let len = random.below(50);
                        let bytes = random.bytes(len);
                        results.push(s.write.unwrap()(s.data, bytes.as_ptr().cast(), len) as i64);
                    } else {
                        let offset = random.below(output.len + 10) as i64;
                        results.push(match random.below(4) {
                            0 => s.seek.unwrap()(s.data, offset, 0),
                            1 => s.seek.unwrap()(s.data, -offset, 1),
                            2 => s.seek.unwrap()(s.data, offset, 1),
                            _ => s.seek.unwrap()(s.data, offset, 2),
                        });
                    }
                    results.extend([s.get_pos.unwrap()(s.data), output.position as i64]);
                    if random.below(30) == 0 {
                        api::array_output_serializer_reset(&mut output);
                    }
                }
                let content = if output.len == 0 { vec![] } else { slice::from_raw_parts(output.bytes, output.len).to_vec() };
                api::array_output_serializer_free(&mut output);
                (results, content)
            });
        }
    });
}

#[test]
fn serializing_to_files() {
    no_leaks(|| {
        let directory = Directory::new();
        let (path, c_path) = directory.file("output");
        let (temporary, _) = directory.file("output.part");
        let mut random = Random(35);
        for i in 0..600 {
            let start = random.next();
            compare!(start, api => {
                let mut random = Random(start);
                let _ = fs::remove_file(&path);
                let mut s = serializer();
                let extension = random.pick(&[c"part", c".part"]).as_ptr();
                let safe = i % 2 == 0;
                assert!(if safe {
                    api::file_output_serializer_init_safe(&mut s, c_path.as_ptr(), extension)
                } else {
                    api::file_output_serializer_init(&mut s, c_path.as_ptr())
                });
                assert_eq!(path.exists(), !safe);
                assert!(s.read.is_none());
                let largest = random.pick(&[10, 100, 10_000]);
                let results = drive(&s, &mut random, &[0], largest);
                api::file_output_serializer_free(&mut s);
                assert!(!temporary.exists());
                let content = fs::read(&path).unwrap();

                let mut s = serializer();
                assert!(api::file_input_serializer_init(&mut s, c_path.as_ptr()));
                assert!(s.write.is_none());
                let mut read = Vec::new();
                for _ in 0..20 {
                    let mut out = vec![0_u8; random.below(1000)];
                    let count = s.read.unwrap()(s.data, out.as_mut_ptr().cast(), out.len());
                    out.truncate(count);
                    let offset = -(random.below(content.len().min(50) + 1) as i64);
                    let origin = random.below(3) as c_int;
                    let offset = if origin == 0 { -offset } else { offset };
                    let sought = s.seek.unwrap()(s.data, offset, origin);
                    if sought == -1 {
                        // Where the position is then depends on the C library.
                        s.seek.unwrap()(s.data, 0, 0);
                    }
                    read.push((out, sought, s.get_pos.unwrap()(s.data)));
                }
                api::file_input_serializer_free(&mut s);
                (results, content, read)
            });
        }
        compare!("missing", api => (
            api::file_input_serializer_init(&mut serializer(), c"/does/not/exist".as_ptr()),
            api::file_output_serializer_init(&mut serializer(), c"/does/not/exist".as_ptr()),
            api::file_output_serializer_init_safe(&mut serializer(), c"/does/not/exist".as_ptr(), c"tmp".as_ptr()),
            api::file_output_serializer_init_safe(&mut serializer(), c_path.as_ptr(), c"".as_ptr()),
        ));
    });
}

#[test]
fn serializing_on_a_thread() {
    no_leaks(|| {
        let directory = Directory::new();
        let (path, c_path) = directory.file("output");
        let mut random = Random(36);
        for _ in 0..150 {
            let start = random.next();
            compare!(start, api => {
                let mut random = Random(start);
                let mut s = serializer();
                // C waits forever if a block does not fit into the buffer.
                let (buffer, block) = random.pick(&[(0, 0), (1 << 20, 1 << 16), (1 << 18, 4096), (1 << 17, 1 << 17)]);
                let largest = random.pick(&[100, 10_000, 100_000]);
                assert!(api::buffered_file_serializer_init(&mut s, c_path.as_ptr(), buffer, block));
                let results = drive(&s, &mut random, &[0], largest);
                api::buffered_file_serializer_free(&mut s);
                (results, fs::read(&path).unwrap())
            });
        }
        compare!("defaults", api => {
            let mut s = serializer();
            assert!(!api::buffered_file_serializer_init_defaults(&mut s, c"/does/not/exist".as_ptr()));
            assert!(api::buffered_file_serializer_init_defaults(&mut s, c_path.as_ptr()));
            s.write.unwrap()(s.data, b"abc".as_ptr().cast(), 3);
            api::buffered_file_serializer_free(&mut s);
            fs::read(&path).unwrap()
        });
        // Smaller than a block, and smaller than what is worth writing on its own
        for (buffer, block) in [(1, 1 << 16), (1000, 1000), (5000, 1 << 20)] {
            let mut s = serializer();
            let bytes = random.bytes(300_000);
            // SAFETY: valid arguments.
            unsafe {
                assert!(rust::buffered_file_serializer_init(
                    &mut s,
                    c_path.as_ptr(),
                    buffer,
                    block
                ));
                for part in bytes.chunks(777) {
                    assert_eq!(s.write.unwrap()(s.data, part.as_ptr().cast(), part.len()), part.len());
                }
                rust::buffered_file_serializer_free(&mut s);
                rust::buffered_file_serializer_free(&mut s);
            }
            assert!(fs::read(&path).unwrap() == bytes);
        }
    });
}

/// A full disk must not hang the encoder or the application.
#[cfg(target_os = "linux")]
#[test]
fn full_disk() {
    let mut s = serializer();
    let bytes = vec![1_u8; 1 << 20];
    // SAFETY: valid arguments.
    unsafe {
        assert!(rust::buffered_file_serializer_init(
            &mut s,
            c"/dev/full".as_ptr(),
            4 << 20,
            1 << 20
        ));
        let failed = (0..1000).any(|_| s.write.unwrap()(s.data, bytes.as_ptr().cast(), bytes.len()) == 0);
        assert!(failed);
        assert_eq!(s.get_pos.unwrap()(s.data), -1);
        assert_eq!(s.seek.unwrap()(s.data, 0, 0), -1);
        rust::buffered_file_serializer_free(&mut s);
    }
}

#[test]
fn task_queue() {
    struct Shared {
        queue: Handler,
        done: AtomicUsize,
        inside: unsafe extern "C" fn(Handler) -> bool,
    }
    unsafe extern "C" fn step(shared: *mut c_void) {
        // SAFETY: the test keeps it alive.
        let shared = unsafe { &*shared.cast::<Shared>() };
        thread::sleep(Duration::from_millis(1));
        // SAFETY: valid queue.
        assert!(unsafe { (shared.inside)(shared.queue) });
        shared.done.fetch_add(1, Ordering::Relaxed);
    }
    no_leaks(|| {
        compare!((), api => {
            let queue = api::os_task_queue_create();
            let shared = Shared { queue, done: AtomicUsize::new(0), inside: api::os_task_queue_inside };
            let pointer = (&raw const shared).cast_mut().cast::<c_void>();
            let add = |count| (0..count).all(|_| api::os_task_queue_queue_task(queue, Some(step), pointer));
            assert!(add(20));
            let waited = api::os_task_queue_wait(queue);
            assert_eq!(shared.done.load(Ordering::Relaxed), 20);
            let inside = api::os_task_queue_inside(queue);
            let waited_again = api::os_task_queue_wait(queue);
            assert!(add(10));
            api::os_task_queue_destroy(queue);
            assert_eq!(shared.done.load(Ordering::Relaxed), 30);
            (waited, inside, waited_again)
        });
        // SAFETY: null is allowed.
        unsafe {
            assert!(!rust::os_task_queue_queue_task(null_mut(), Some(step), null_mut()));
            assert!(!rust::os_task_queue_wait(null_mut()));
            rust::os_task_queue_destroy(null_mut());
        }
    });
}

/// `cargo test --release --features reference --test util_against_c -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn speed() {
    unsafe extern "C" fn nothing(_: *mut c_void, _: *mut CallData) {}
    /// The fastest of several rounds, in nanoseconds per call
    fn time(mut call: impl FnMut()) -> f64 {
        const CALLS: u32 = 20_000;
        let round = |_| {
            let start = Instant::now();
            (0..CALLS).for_each(|_| call());
            start.elapsed().as_secs_f64() * 1e9 / f64::from(CALLS)
        };
        (0..100).map(round).fold(f64::MAX, f64::min)
    }
    macro_rules! measure {
        ($api:ident) => {{
            use $api as api;
            // SAFETY: valid arguments.
            unsafe {
                let handler = api::signal_handler_create();
                let mut config = null_mut();
                let mut text = String::new();
                for i in 0..30 {
                    let name = cstr(&format!("void signal_{i}(ptr source)"));
                    api::signal_handler_add(handler, name.as_ptr());
                    text += &format!("[Section{i}]\nNumber=5\nText=abc\n");
                }
                api::signal_handler_connect(handler, c"signal_20".as_ptr(), Some(nothing), null_mut());
                api::config_open_string(&mut config, cstr(&text).as_ptr());
                let value = 5_i64;
                let shader = cstr(&"uniform float4x4 ViewProj; float a(float b) { return b * 2.0; }\n".repeat(100));
                let results = [
                    time(|| api::bfree(api::bmalloc(256))),
                    time(|| api::signal_handler_signal(handler, c"signal_20".as_ptr(), null_mut())),
                    time(|| {
                        api::config_get_int(config, c"Section20".as_ptr(), c"Number".as_ptr());
                    }),
                    time(|| {
                        let mut memory = [0_usize; 16];
                        let mut data = CallData {
                            stack: memory.as_mut_ptr().cast(),
                            size: 8,
                            capacity: 128,
                            fixed: true,
                        };
                        api::calldata_set_data(&mut data, c"source".as_ptr(), (&raw const value).cast(), 8);
                    }),
                    {
                        let start = Instant::now();
                        for _ in 0..200 {
                            api::bfree(api::dump_parse(shader.as_ptr(), null(), null()).cast());
                        }
                        start.elapsed().as_secs_f64() * 1e9 / 200.0
                    },
                ];
                api::config_close(config);
                api::signal_handler_destroy(handler);
                results
            }
        }};
    }
    let names = [
        "bmalloc and bfree",
        "signal",
        "config_get_int",
        "calldata_set_data",
        "shader preprocessing",
    ];
    for ((name, rust), c) in names.iter().zip(measure!(rust)).zip(measure!(c)) {
        println!("{name}: Rust {rust:.1} ns, C {c:.1} ns");
    }
}
