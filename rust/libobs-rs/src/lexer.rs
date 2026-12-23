//! Splits text into words, numbers, whitespace and symbols (`util/lexer.h`).

use crate::mem::{self, text, Array};
use std::cmp::Ordering;
use std::ffi::{c_char, c_int};
use std::ptr;

/// Part of a string that belongs to someone else.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StrRef {
    pub array: *const c_char,
    pub len: usize,
}

impl StrRef {
    pub const EMPTY: Self = Self {
        array: ptr::null(),
        len: 0,
    };

    /// The first character, or 0 if there is none.
    ///
    /// # Safety
    /// The text must still be allocated. This holds for all functions here.
    pub unsafe fn first(&self) -> u8 {
        // SAFETY: guaranteed by the caller.
        unsafe { self.bytes() }.first().copied().unwrap_or(0)
    }

    pub unsafe fn bytes<'a>(&self) -> &'a [u8] {
        // SAFETY: guaranteed by the caller.
        unsafe { crate::bytes(self.array.cast(), self.len) }
    }

    /// The text up to the first terminator, or `None` if the reference is null or empty.
    unsafe fn content<'a>(&self) -> Option<&'a [u8]> {
        // SAFETY: guaranteed by the caller.
        let bytes = until_terminator(unsafe { self.bytes() });
        (!bytes.is_empty()).then_some(bytes)
    }

    /// Appends text that directly follows.
    pub fn extend(&mut self, next: &Self) {
        if self.array.is_null() {
            *self = *next;
        } else {
            self.len += next.len;
        }
    }
}

pub fn until_terminator(text: &[u8]) -> &[u8] {
    &text[..memchr::memchr(0, text).unwrap_or(text.len())]
}

/// Orders text the way C does, where `char` may be signed.
fn compare(a: &[u8], b: &[u8], fold: impl Fn(u8) -> u8) -> c_int {
    let key = |text: &&[u8], index| text.get(index).map_or(0, |&byte| fold(byte) as c_char);
    (0..a.len().max(b.len()))
        .map(|index| key(&a, index).cmp(&key(&b, index)))
        .find(|order| order.is_ne())
        .unwrap_or(Ordering::Equal) as c_int
}

/// # Safety
/// `a` must be null or a valid reference, and `b` null or terminated.
unsafe fn compare_with_string(a: *const StrRef, b: *const c_char, fold: impl Fn(u8) -> u8) -> c_int {
    // SAFETY: guaranteed by the caller.
    let (a, b) = unsafe { (a.as_ref().and_then(|a| a.content()), text(b).unwrap_or_default()) };
    match a {
        Some(a) => compare(a, b, fold),
        None => -c_int::from(!b.is_empty()),
    }
}

/// An empty reference comes before everything, and everything comes before an empty one.
///
/// # Safety
/// The pointers must be null or valid references.
unsafe fn compare_references(a: *const StrRef, b: *const StrRef, fold: impl Fn(u8) -> u8) -> c_int {
    // SAFETY: guaranteed by the caller.
    let content = |reference: *const StrRef| unsafe { reference.as_ref().and_then(|r| r.content()) };
    match (content(a), content(b)) {
        (Some(a), Some(b)) => compare(a, b, fold),
        (None, None) => 0,
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn strref_cmp(a: *const StrRef, b: *const c_char) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare_with_string(a, b, |byte| byte) }
}

#[no_mangle]
pub unsafe extern "C" fn strref_cmpi(a: *const StrRef, b: *const c_char) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare_with_string(a, b, |byte| byte.to_ascii_uppercase()) }
}

#[no_mangle]
pub unsafe extern "C" fn strref_cmp_strref(a: *const StrRef, b: *const StrRef) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare_references(a, b, |byte| byte) }
}

#[no_mangle]
pub unsafe extern "C" fn strref_cmpi_strref(a: *const StrRef, b: *const StrRef) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe { compare_references(a, b, |byte| byte.to_ascii_uppercase()) }
}

/// The number to check, without its sign.
///
/// # Safety
/// `number` must be null, valid for `size` bytes, or terminated if `size` is 0.
unsafe fn unsigned<'a>(number: *const c_char, size: usize) -> &'a [u8] {
    // SAFETY: guaranteed by the caller.
    let number = unsafe {
        match size {
            0 => text(number).unwrap_or_default(),
            size => until_terminator(crate::bytes(number.cast(), size)),
        }
    };
    number
        .strip_prefix(b"-")
        .or(number.strip_prefix(b"+"))
        .unwrap_or(number)
}

#[no_mangle]
pub unsafe extern "C" fn valid_int_str(number: *const c_char, size: usize) -> bool {
    // SAFETY: guaranteed by the caller.
    let digits = unsafe { unsigned(number, size) };
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

#[no_mangle]
pub unsafe extern "C" fn valid_float_str(number: *const c_char, size: usize) -> bool {
    let (mut found_number, mut found_exponent, mut found_point) = (false, false, false);
    // SAFETY: guaranteed by the caller.
    for byte in unsafe { unsigned(number, size) } {
        match byte {
            b'.' if found_number && !found_point && !found_exponent => found_point = true,
            b'e' if found_number && !found_exponent => {
                found_exponent = true;
                found_number = false;
            }
            b'-' | b'+' if found_number && found_exponent => {}
            b'0'..=b'9' => found_number = true,
            _ => return false,
        }
    }
    found_number
}

pub const ERROR: c_int = 0;
pub const WARNING: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ErrorItem {
    error: *mut c_char,
    file: *const c_char,
    row: u32,
    column: u32,
    level: c_int,
}

#[repr(C)]
pub struct ErrorData {
    errors: Array<ErrorItem>,
}

impl ErrorData {
    pub const fn new() -> Self {
        Self { errors: Array::new() }
    }

    pub fn add(&mut self, file: *const c_char, (row, column): (u32, u32), message: &[u8], level: c_int) {
        self.errors.push(ErrorItem {
            error: mem::string(message),
            file,
            row,
            column,
            level,
        });
    }

    pub fn has_errors(&self) -> bool {
        self.errors.as_slice().iter().any(|item| item.level == ERROR)
    }

    /// One line for each message.
    pub fn report(&self) -> Vec<u8> {
        let mut report = Vec::new();
        for item in self.errors.as_slice() {
            // SAFETY: the messages belong to the list, and file names outlive it.
            let (file, error) = unsafe { (text(item.file), text(item.error)) };
            report.extend_from_slice(file.unwrap_or(b"(null)"));
            report.extend_from_slice(format!(" ({}, {}): ", item.row, item.column).as_bytes());
            report.extend_from_slice(error.unwrap_or(b"(null)"));
            report.push(b'\n');
        }
        report
    }

    pub fn free(&mut self) {
        for item in self.errors.as_slice() {
            // SAFETY: the messages belong to the list.
            unsafe { crate::bmem::bfree(item.error.cast()) };
        }
        self.errors.free();
    }
}

#[no_mangle]
pub unsafe extern "C" fn error_data_add(
    data: *mut ErrorData,
    file: *const c_char,
    row: u32,
    column: u32,
    message: *const c_char,
    level: c_int,
) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        if let Some(data) = data.as_mut() {
            data.add(file, (row, column), text(message).unwrap_or_default(), level);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn error_data_buildstring(data: *const ErrorData) -> *mut c_char {
    // SAFETY: guaranteed by the caller.
    let report = unsafe { &*data }.report();
    if report.is_empty() {
        ptr::null_mut()
    } else {
        mem::string(&report)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub enum Kind {
    None,
    Alpha,
    Digit,
    Whitespace,
    Other,
}

pub fn is_newline(byte: u8) -> bool {
    matches!(byte, b'\r' | b'\n')
}

pub fn is_space_or_tab(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

/// Size of the line break that starts with these two bytes, or 0.
pub fn newline_size(first: u8, second: u8) -> usize {
    match (first, second) {
        (b'\r', b'\n') | (b'\n', b'\r') => 2,
        (b'\r' | b'\n', _) => 1,
        _ => 0,
    }
}

fn kind(byte: u8) -> Kind {
    match byte {
        b' ' | b'\t' | b'\r' | b'\n' => Kind::Whitespace,
        b'0'..=b'9' => Kind::Digit,
        b'a'..=b'z' | b'A'..=b'Z' => Kind::Alpha,
        _ => Kind::Other,
    }
}

/// Finds a token: a run of letters, a run of digits, one line break, or any other single
/// character. `byte` must return 0 at the end of the text, and is not called past it.
///
/// Returns its start and kind, if there is one, and where to continue.
fn scan(byte: impl Fn(usize) -> u8, skip_whitespace: bool) -> (Option<(usize, Kind)>, usize) {
    let mut at = 0;
    if skip_whitespace {
        while kind(byte(at)) == Kind::Whitespace {
            at += 1;
        }
    }
    let start = at;
    let first = byte(start);
    if first == 0 {
        return (None, start);
    }
    let kind = match kind(first) {
        run @ (Kind::Alpha | Kind::Digit) => {
            while kind(byte(at)) == run {
                at += 1;
            }
            run
        }
        single => {
            at += newline_size(first, byte(at + 1)).max(1);
            single
        }
    };
    (Some((start, kind)), at)
}

/// A token of a [`Tokens`] text, as positions in it.
#[derive(Clone, Copy)]
pub struct Token {
    pub start: usize,
    pub end: usize,
    pub kind: Kind,
}

/// Reads the tokens of a text, whitespace included.
pub struct Tokens<'a> {
    pub text: &'a [u8],
    pub at: usize,
}

impl<'a> Tokens<'a> {
    /// The text ends at the first terminator.
    pub fn new(text: &'a [u8]) -> Self {
        Self {
            text: until_terminator(text),
            at: 0,
        }
    }

    /// The byte at a position, or 0 after the end.
    pub fn byte(&self, at: usize) -> u8 {
        self.text.get(at).copied().unwrap_or(0)
    }

    /// The first byte of a token.
    pub fn first(&self, token: Token) -> u8 {
        self.byte(token.start)
    }
}

impl Iterator for Tokens<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        let base = self.at;
        let (found, end) = scan(|offset| self.byte(base + offset), false);
        self.at = base + end;
        found.map(|(start, kind)| Token {
            start: base + start,
            end: self.at,
            kind,
        })
    }
}

#[repr(C)]
pub struct BaseToken {
    text: StrRef,
    kind: Kind,
    passed_whitespace: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Lexer {
    pub text: *mut c_char,
    pub offset: *const c_char,
}

impl Lexer {
    pub const fn new() -> Self {
        Self {
            text: ptr::null_mut(),
            offset: ptr::null(),
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn lexer_getbasetoken(
    lexer: *mut Lexer,
    token: *mut BaseToken,
    ignore_whitespace: c_int,
) -> bool {
    // SAFETY: guaranteed by the caller. `scan` stops at the terminator.
    unsafe {
        let offset = (*lexer).offset;
        if offset.is_null() {
            return false;
        }
        let (found, end) = scan(|index| *offset.add(index) as u8, ignore_whitespace == 1);
        (*lexer).offset = offset.add(end);
        let Some((start, kind)) = found else {
            return false;
        };
        (*token).text = StrRef {
            array: offset.add(start),
            len: end - start,
        };
        (*token).kind = kind;
        true
    }
}

/// Row and column of a position in a text, counted from 1. Positions that are not in the
/// text count as its start.
///
/// # Safety
/// `start` must be null or a terminated string.
pub unsafe fn position(start: *const c_char, position: *const c_char) -> (u32, u32) {
    // SAFETY: guaranteed by the caller.
    let bytes = unsafe { text(start) }.unwrap_or_default();
    let offset = position.addr().wrapping_sub(start.addr());
    if offset > bytes.len() {
        return (1, 1);
    }
    let (mut row, mut column, mut at) = (1, 1, 0);
    while at < offset {
        match newline_size(bytes[at], bytes.get(at + 1).copied().unwrap_or(0)) {
            0 => {
                column += 1;
                at += 1;
            }
            size => {
                row += 1;
                column = 1;
                at += size;
            }
        }
    }
    (row, column)
}

#[no_mangle]
pub unsafe extern "C" fn lexer_getstroffset(lexer: *const Lexer, at: *const c_char, row: *mut u32, column: *mut u32) {
    if !at.is_null() {
        // SAFETY: guaranteed by the caller.
        unsafe { (*row, *column) = position((*lexer).text, at) };
    }
}
