//! Strings (`util/dstr.h`): comparison, searching, splitting, and the growable `dstr`.
//!
//! Comparisons ignore the case of ASCII letters. For `wchar_t` the C runtime decides.

use crate::bmem::{bfree, bmalloc, brealloc};
use crate::lexer::StrRef;
use crate::mem::{self, text};
use crate::utf8::wchar_to_utf8;
use std::ffi::{c_char, c_int};
use std::{ptr, slice};

#[cfg(windows)]
pub type WideChar = u16;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub type WideChar = u32;
#[cfg(not(any(windows, all(target_os = "linux", target_arch = "aarch64"))))]
pub type WideChar = i32;

#[cfg(windows)]
type WideInt = u16;
#[cfg(not(windows))]
type WideInt = u32;

extern "C" {
    fn towupper(character: WideInt) -> WideInt;
    fn towlower(character: WideInt) -> WideInt;
    fn os_mbs_to_utf8_ptr(text: *const c_char, len: usize, out: *mut *mut c_char) -> usize;
    fn os_utf8_to_wcs_ptr(text: *const c_char, len: usize, out: *mut *mut WideChar) -> usize;
}

/// `char` or `wchar_t`
trait Character: Copy + Ord + Default + 'static {
    fn upper(self) -> Self;
    fn is_padding(self) -> bool;
}

impl Character for c_char {
    fn upper(self) -> Self {
        (self as u8).to_ascii_uppercase() as Self
    }

    fn is_padding(self) -> bool {
        matches!(self as u8, b' ' | b'\t' | b'\n' | b'\r')
    }
}

impl Character for WideChar {
    fn upper(self) -> Self {
        // SAFETY: takes any character.
        unsafe { towupper(self as WideInt) as Self }
    }

    fn is_padding(self) -> bool {
        self == b' '.into() || self == b'\t'.into() || self == b'\n'.into() || self == b'\r'.into()
    }
}

/// Compares up to `limit` characters. A null pointer counts as an empty string.
///
/// # Safety
/// The strings must be null or terminated.
unsafe fn compare<T: Character>(a: *const T, b: *const T, limit: usize, fold: impl Fn(T) -> T) -> c_int {
    let empty = T::default();
    let a = if a.is_null() { &empty } else { a };
    let b = if b.is_null() { &empty } else { b };
    for index in 0..limit {
        // SAFETY: neither string has ended before this index.
        let (x, y) = unsafe { (fold(*a.add(index)), fold(*b.add(index))) };
        if x != y {
            return if x < y { -1 } else { 1 };
        }
        if x == T::default() {
            break;
        }
    }
    0
}

/// # Safety
/// `text` must be a terminated string.
unsafe fn length<T: Character>(text: *const T) -> usize {
    // SAFETY: the terminator has not been passed yet.
    (0..).take_while(|&i| unsafe { *text.add(i) } != T::default()).count()
}

/// # Safety
/// The strings must be null or terminated.
unsafe fn find_ignoring_case<T: Character>(text: *const T, find: *const T) -> *mut T {
    if text.is_null() || find.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: every start is within the terminated text.
    unsafe {
        let wanted = length(find);
        (0..=length(text))
            .map(|start| text.add(start))
            .find(|&start| compare(start, find, wanted, T::upper) == 0)
            .map_or(ptr::null_mut(), <*const T>::cast_mut)
    }
}

/// Removes spaces, tabs and line breaks around the text.
///
/// # Safety
/// `text` must be null or a terminated string that may be written to.
unsafe fn trim<T: Character>(text: *mut T) -> *mut T {
    if !text.is_null() {
        // SAFETY: guaranteed by the caller.
        let characters = unsafe { slice::from_raw_parts_mut(text, length(text) + 1) };
        let end = characters.len() - 1;
        let start = characters[..end].iter().position(|c| !c.is_padding()).unwrap_or(end);
        let kept = characters[start..end]
            .iter()
            .rposition(|c| !c.is_padding())
            .map_or(0, |last| last + 1);
        characters.copy_within(start..start + kept, 0);
        characters[kept..].fill(T::default());
    }
    text
}

#[no_mangle]
pub unsafe extern "C" fn astrcmpi(a: *const c_char, b: *const c_char) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare(a, b, usize::MAX, c_char::upper) }
}

#[no_mangle]
pub unsafe extern "C" fn wstrcmpi(a: *const WideChar, b: *const WideChar) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare(a, b, usize::MAX, WideChar::upper) }
}

#[no_mangle]
pub unsafe extern "C" fn astrcmp_n(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare(a, b, n, |c| c) }
}

#[no_mangle]
pub unsafe extern "C" fn wstrcmp_n(a: *const WideChar, b: *const WideChar, n: usize) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare(a, b, n, |c| c) }
}

#[no_mangle]
pub unsafe extern "C" fn astrcmpi_n(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare(a, b, n, c_char::upper) }
}

#[no_mangle]
pub unsafe extern "C" fn wstrcmpi_n(a: *const WideChar, b: *const WideChar, n: usize) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare(a, b, n, WideChar::upper) }
}

#[no_mangle]
pub unsafe extern "C" fn astrstri(text: *const c_char, find: *const c_char) -> *mut c_char {
    // SAFETY: guaranteed by the caller.
    unsafe { find_ignoring_case(text, find) }
}

#[no_mangle]
pub unsafe extern "C" fn wstrstri(text: *const WideChar, find: *const WideChar) -> *mut WideChar {
    // SAFETY: guaranteed by the caller.
    unsafe { find_ignoring_case(text, find) }
}

#[no_mangle]
pub unsafe extern "C" fn strdepad(text: *mut c_char) -> *mut c_char {
    // SAFETY: guaranteed by the caller.
    unsafe { trim(text) }
}

#[no_mangle]
pub unsafe extern "C" fn wcsdepad(text: *mut WideChar) -> *mut WideChar {
    // SAFETY: guaranteed by the caller.
    unsafe { trim(text) }
}

/// Returns a null-terminated table of the parts, followed by their text, in one block.
#[no_mangle]
pub unsafe extern "C" fn strlist_split(
    list: *const c_char,
    separator: c_char,
    include_empty: bool,
) -> *mut *mut c_char {
    // SAFETY: guaranteed by the caller.
    let Some(list) = (unsafe { text(list) }) else {
        return ptr::null_mut();
    };
    let parts = || {
        list.split(|&byte| byte == separator as u8)
            .filter(|part| include_empty || !part.is_empty())
    };
    let (count, size) = parts().fold((0, 0), |(count, size), part| (count + 1, size + part.len() + 1));
    let table_size = (count + 1) * size_of::<*mut c_char>();
    // SAFETY: the block has room for `count` pointers, a null pointer, and every part
    // with its terminator.
    unsafe {
        let table: *mut *mut c_char = bmalloc(table_size + size).cast();
        let mut out = table.cast::<u8>().add(table_size);
        for (index, part) in parts().enumerate() {
            *table.add(index) = out.cast();
            ptr::copy_nonoverlapping(part.as_ptr(), out, part.len());
            *out.add(part.len()) = 0;
            out = out.add(part.len() + 1);
        }
        *table.add(count) = ptr::null_mut();
        table
    }
}

#[no_mangle]
pub unsafe extern "C" fn strlist_free(list: *mut *mut c_char) {
    // SAFETY: the list came from `strlist_split`.
    unsafe { bfree(list.cast()) }
}

/// A growable string. `array` is null, or holds `len` characters and a terminator.
#[repr(C)]
pub struct Dstr {
    array: *mut c_char,
    len: usize,
    capacity: usize,
}

impl Dstr {
    pub const fn new() -> Self {
        Self {
            array: ptr::null_mut(),
            len: 0,
            capacity: 0,
        }
    }

    pub fn into_raw(self) -> *mut c_char {
        self.array
    }

    fn free(&mut self) {
        // SAFETY: `array` is null or came from this allocator, and is forgotten here.
        unsafe { bfree(self.array.cast()) };
        *self = Self::new();
    }

    fn reserve(&mut self, needed: usize) {
        if needed > self.capacity {
            let capacity = needed.max(self.capacity.saturating_mul(2));
            // SAFETY: `array` is null or came from this allocator.
            self.array = unsafe { brealloc(self.array.cast(), capacity) }.cast();
            self.capacity = capacity;
        }
    }

    fn set_len(&mut self, len: usize) {
        self.reserve(len + 1);
        // SAFETY: there is room for the terminator.
        unsafe { *self.array.add(len) = 0 };
        self.len = len;
    }

    fn contains(&self, address: *const c_char) -> bool {
        !self.array.is_null() && (self.array.addr()..self.array.addr() + self.capacity).contains(&address.addr())
    }

    /// Replaces the contents with a copy that has no spare room.
    ///
    /// # Safety
    /// `text` must be valid for `len` bytes. It may be part of this string.
    unsafe fn assign(&mut self, text: *const c_char, len: usize) {
        let copy = if len == 0 || text.is_null() {
            Self::new()
        } else {
            Self {
                // SAFETY: guaranteed by the caller.
                array: mem::string(unsafe { slice::from_raw_parts(text.cast(), len) }),
                len,
                capacity: len + 1,
            }
        };
        self.free();
        *self = copy;
    }

    /// # Safety
    /// `text` must be valid for `len` bytes. It may be part of this string.
    unsafe fn insert(&mut self, at: usize, text: *const c_char, len: usize) {
        if self.contains(text) {
            // SAFETY: guaranteed by the caller.
            let copy = unsafe { slice::from_raw_parts(text, len) }.to_vec();
            // SAFETY: the copy is separate from this string.
            return unsafe { self.insert(at, copy.as_ptr(), len) };
        }
        let at = at.min(self.len);
        let old = self.len;
        self.set_len(old + len);
        // SAFETY: there is room for `old + len` characters, `at` is at most `old`, and
        // the text is not in this buffer.
        unsafe {
            let gap = self.array.add(at);
            ptr::copy(gap, gap.add(len), old - at);
            ptr::copy_nonoverlapping(text, gap, len);
        }
    }

    /// The text up to the first terminator, which is where C functions stop.
    fn text(&self) -> &[u8] {
        // SAFETY: `array` is null or terminated.
        unsafe { text(self.array) }.unwrap_or_default()
    }

    fn is_empty(&self) -> bool {
        self.len == 0 || self.text().is_empty()
    }

    fn replace(&mut self, find: &[u8], with: &[u8]) {
        if self.is_empty() || find.is_empty() {
            return;
        }
        let old = self.text().len();
        let new = mem::replace(self.text(), find, with);
        self.reserve(new.len() + 1);
        // SAFETY: there is room for the text and its terminator.
        unsafe {
            ptr::copy_nonoverlapping(new.as_ptr().cast(), self.array, new.len());
            *self.array.add(new.len()) = 0;
        }
        self.len = self.len - old + new.len();
    }
}

/// The array and length of a `dstr` that may be the same one that is being changed.
///
/// # Safety
/// `source` must be valid for reading.
unsafe fn parts(source: *const Dstr) -> (*const c_char, usize) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let array = (*source).array;
        (array, if array.is_null() { 0 } else { (*source).len })
    }
}

/// # Safety
/// `text` must be null or valid for reading.
unsafe fn starts_empty(text: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    text.is_null() || unsafe { *text } == 0
}

#[no_mangle]
pub unsafe extern "C" fn dstr_init_copy_strref(dst: *mut Dstr, src: *const StrRef) {
    // SAFETY: guaranteed by the caller. `dst` is not initialised.
    unsafe {
        dst.write(Dstr::new());
        dstr_copy_strref(dst, src);
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_copy(dst: *mut Dstr, source: *const c_char) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let dst = &mut *dst;
        if starts_empty(source) {
            dst.free();
        } else {
            let len = length(source);
            // Only grows, unlike `dstr_ncopy`
            let within = dst.contains(source);
            if !within {
                dst.reserve(len + 1);
            }
            ptr::copy(source, dst.array, len);
            dst.set_len(len);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_copy_strref(dst: *mut Dstr, src: *const StrRef) {
    // SAFETY: guaranteed by the caller.
    unsafe { (*dst).assign((*src).array, (*src).len) }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_ncopy(dst: *mut Dstr, source: *const c_char, len: usize) {
    // SAFETY: guaranteed by the caller.
    unsafe { (*dst).assign(source, len) }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_ncopy_dstr(dst: *mut Dstr, src: *const Dstr, len: usize) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let (source, available) = parts(src);
        (*dst).assign(source, len.min(available));
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_cat_dstr(dst: *mut Dstr, src: *const Dstr) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let (source, len) = parts(src);
        if len != 0 {
            (*dst).insert(usize::MAX, source, len);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_cat_strref(dst: *mut Dstr, src: *const StrRef) {
    // SAFETY: guaranteed by the caller.
    unsafe { dstr_ncat(dst, (*src).array, (*src).len) }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_ncat(dst: *mut Dstr, source: *const c_char, len: usize) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        if len != 0 && !starts_empty(source) {
            (*dst).insert(usize::MAX, source, len);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_ncat_dstr(dst: *mut Dstr, src: *const Dstr, len: usize) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let (source, available) = parts(src);
        dstr_ncat(dst, source, len.min(available));
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_insert(dst: *mut Dstr, at: usize, source: *const c_char) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        if !starts_empty(source) {
            (*dst).insert(at, source, length(source));
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_insert_dstr(dst: *mut Dstr, at: usize, src: *const Dstr) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let (source, len) = parts(src);
        if len != 0 {
            (*dst).insert(at, source, len);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_insert_ch(dst: *mut Dstr, at: usize, character: c_char) {
    // SAFETY: guaranteed by the caller.
    unsafe { (*dst).insert(at, &character, 1) }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_remove(dst: *mut Dstr, at: usize, count: usize) {
    // SAFETY: guaranteed by the caller.
    let dst = unsafe { &mut *dst };
    if count == 0 {
        return;
    }
    if count == dst.len {
        dst.free();
        return;
    }
    let at = at.min(dst.len);
    let count = count.min(dst.len - at);
    let end = at + count;
    if count != 0 {
        // SAFETY: both ranges are within the string and its terminator.
        unsafe { ptr::copy(dst.array.add(end), dst.array.add(at), dst.len - end + 1) };
        dst.len -= count;
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_safe_printf(
    dst: *mut Dstr,
    format: *const c_char,
    val1: *const c_char,
    val2: *const c_char,
    val3: *const c_char,
    val4: *const c_char,
) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        dstr_copy(dst, format);
        for (name, value) in [b"$1", b"$2", b"$3", b"$4"].into_iter().zip([val1, val2, val3, val4]) {
            if let Some(value) = text(value) {
                (*dst).replace(name, value);
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_replace(dst: *mut Dstr, find: *const c_char, with: *const c_char) {
    // SAFETY: guaranteed by the caller.
    unsafe { (*dst).replace(text(find).unwrap_or_default(), text(with).unwrap_or_default()) }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_depad(dst: *mut Dstr) {
    // SAFETY: guaranteed by the caller.
    let dst = unsafe { &mut *dst };
    if !dst.array.is_null() {
        // SAFETY: the string is terminated.
        unsafe { trim(dst.array) };
        dst.len = dst.text().len();
        if dst.len == 0 {
            dst.free();
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_left(dst: *mut Dstr, src: *const Dstr, count: usize) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let (source, available) = parts(src);
        let count = count.min(available);
        if count == 0 {
            (*dst).free();
            return;
        }
        (*dst).set_len(count);
        if !ptr::eq(dst, src) {
            ptr::copy(source, (*dst).array, count);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_mid(dst: *mut Dstr, src: *const Dstr, start: usize, count: usize) {
    // SAFETY: guaranteed by the caller. The start is at most the length.
    unsafe {
        let (source, available) = parts(src);
        let start = start.min(available);
        (*dst).assign(source.wrapping_add(start), count.min(available - start));
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_right(dst: *mut Dstr, src: *const Dstr, start: usize) {
    // SAFETY: guaranteed by the caller.
    unsafe { dstr_mid(dst, src, start, usize::MAX) }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_from_mbs(dst: *mut Dstr, source: *const c_char) {
    let mut array = ptr::null_mut();
    // SAFETY: guaranteed by the caller.
    unsafe {
        let len = os_mbs_to_utf8_ptr(source, 0, &mut array);
        (*dst).free();
        if !array.is_null() {
            let capacity = len + 1;
            *dst = Dstr { array, len, capacity };
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_to_mbs(src: *const Dstr) -> *mut c_char {
    let mut array = ptr::null_mut();
    // SAFETY: guaranteed by the caller.
    unsafe { os_mbs_to_utf8_ptr((*src).array, (*src).len, &mut array) };
    array
}

#[no_mangle]
pub unsafe extern "C" fn dstr_to_wcs(src: *const Dstr) -> *mut WideChar {
    let mut array = ptr::null_mut();
    // SAFETY: guaranteed by the caller.
    unsafe { os_utf8_to_wcs_ptr((*src).array, (*src).len, &mut array) };
    array
}

#[no_mangle]
pub unsafe extern "C" fn dstr_from_wcs(dst: *mut Dstr, source: *const WideChar) {
    // SAFETY: guaranteed by the caller. The string has room for what was measured.
    unsafe {
        let len = wchar_to_utf8(source.cast(), 0, ptr::null_mut(), 0, 0);
        if len == 0 {
            (*dst).free();
        } else {
            (*dst).set_len(len);
            wchar_to_utf8(source.cast(), 0, (*dst).array, len + 1, 0);
        }
    }
}

/// # Safety
/// `dst` must be a valid string.
unsafe fn convert_case(dst: *mut Dstr, convert: unsafe extern "C" fn(WideInt) -> WideInt) {
    // SAFETY: guaranteed by the caller. The converted copy is terminated.
    unsafe {
        if (*dst).is_empty() {
            return;
        }
        let wide = dstr_to_wcs(dst);
        if wide.is_null() {
            return;
        }
        for character in slice::from_raw_parts_mut(wide, length(wide)) {
            *character = convert(*character as WideInt) as WideChar;
        }
        dstr_from_wcs(dst, wide);
        bfree(wide.cast());
    }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_to_upper(dst: *mut Dstr) {
    // SAFETY: guaranteed by the caller.
    unsafe { convert_case(dst, towupper) }
}

#[no_mangle]
pub unsafe extern "C" fn dstr_to_lower(dst: *mut Dstr) {
    // SAFETY: guaranteed by the caller.
    unsafe { convert_case(dst, towlower) }
}
