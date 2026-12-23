//! Localised strings (`util/text-lookup.h`).

use crate::file;
use crate::lexer::{Kind, Tokens};
use crate::mem::{replace, text};
use std::collections::HashMap;
use std::ffi::{c_char, CString};
use std::fs::File;
use std::path::PathBuf;
use std::ptr;

#[derive(Default)]
pub struct TextLookup {
    items: HashMap<Box<[u8]>, CString>,
}

/// Reads `name = "value"` lines. `#` starts a comment.
struct Parser<'a> {
    tokens: Tokens<'a>,
}

impl<'a> Parser<'a> {
    /// The contents of a quoted string, with the position after its opening quote. It ends
    /// at the closing quote or the end of the line.
    fn quoted(&mut self) -> &'a [u8] {
        let start = self.tokens.at;
        let mut escaped = false;
        loop {
            match self.tokens.byte(self.tokens.at) {
                0 | b'\n' => {
                    let text = &self.tokens.text[start..self.tokens.at];
                    return text.strip_suffix(b"\"").unwrap_or(text);
                }
                b'"' if !escaped => {
                    self.tokens.at += 1;
                    return &self.tokens.text[start..self.tokens.at - 1];
                }
                byte => escaped = byte == b'\\' && !escaped,
            }
            self.tokens.at += 1;
        }
    }

    /// The next name, value, `=`, or whitespace character.
    fn next(&mut self) -> Option<&'a [u8]> {
        let mut start = None;
        while let Some(token) = self.tokens.next() {
            let first = self.tokens.first(token);
            let single = token.kind == Kind::Whitespace || first == b'=';
            match start {
                None if first == b'#' => {
                    let rest = &self.tokens.text[self.tokens.at..];
                    self.tokens.at += memchr::memchr(b'\n', rest).unwrap_or(rest.len());
                }
                None if first == b'"' => return Some(self.quoted()).filter(|text| !text.is_empty()),
                None if single => return Some(&self.tokens.text[token.start..token.end]),
                None => start = Some(token.start),
                Some(start) if single || first == b'#' => {
                    self.tokens.at = token.start;
                    return Some(&self.tokens.text[start..token.start]);
                }
                Some(_) => {}
            }
        }
        start.map(|start| &self.tokens.text[start..])
    }

    fn skip_line(&mut self) -> Option<()> {
        while !starts_with_newline(self.next()?) {}
        Some(())
    }

    fn entry(&mut self) -> Option<Option<(&'a [u8], &'a [u8])>> {
        let name = self.next()?;
        if starts_with_newline(name) {
            return Some(None);
        }
        let mut value = self.next()?;
        if value.starts_with(b"=") {
            value = self.next()?;
        }
        Some((!starts_with_newline(value)).then_some((name, value)))
    }
}

fn starts_with_newline(text: &[u8]) -> bool {
    text.first() == Some(&b'\n')
}

fn unescape(value: &[u8]) -> CString {
    let escapes: [(&[u8], &[u8]); 4] = [(b"\\n", b"\n"), (b"\\t", b"\t"), (b"\\r", b"\r"), (b"\\\"", b"\"")];
    let value = escapes.iter().fold(value.to_vec(), |value, (escape, character)| {
        replace(&value, escape, character)
    });
    CString::new(value).unwrap_or_default()
}

impl TextLookup {
    fn parse(&mut self, text: &[u8]) {
        let mut parser = Parser {
            tokens: Tokens::new(text),
        };
        while let Some(entry) = parser.entry() {
            if let Some((name, value)) = entry {
                self.items.insert(name.into(), unescape(value));
                if parser.skip_line().is_none() {
                    break;
                }
            }
        }
    }

    /// Whether the file could be read and was not empty.
    fn add(&mut self, path: Option<PathBuf>) -> bool {
        let Some(mut text) = path
            .and_then(|path| File::open(path).ok())
            .and_then(|file| file::read_text(file).ok())
            .filter(|text| !text.is_empty())
        else {
            return false;
        };
        for byte in text.iter_mut().filter(|byte| **byte == b'\r') {
            *byte = b' ';
        }
        self.parse(&text);
        true
    }
}

#[no_mangle]
pub unsafe extern "C" fn text_lookup_create(path: *const c_char) -> *mut TextLookup {
    let mut lookup = Box::<TextLookup>::default();
    // SAFETY: guaranteed by the caller.
    if lookup.add(unsafe { file::path(path) }) {
        Box::into_raw(lookup)
    } else {
        ptr::null_mut()
    }
}

#[no_mangle]
pub unsafe extern "C" fn text_lookup_add(lookup: *mut TextLookup, path: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe { lookup.as_mut().is_some_and(|lookup| lookup.add(file::path(path))) }
}

#[no_mangle]
pub unsafe extern "C" fn text_lookup_destroy(lookup: *mut TextLookup) {
    if !lookup.is_null() {
        // SAFETY: it came from `text_lookup_create`.
        drop(unsafe { Box::from_raw(lookup) });
    }
}

#[no_mangle]
pub unsafe extern "C" fn text_lookup_getstr(
    lookup: *const TextLookup,
    name: *const c_char,
    out: *mut *const c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let value = lookup
            .as_ref()
            .zip(text(name))
            .and_then(|(lookup, name)| lookup.items.get(name));
        if let Some(value) = value {
            *out = value.as_ptr();
        }
        value.is_some()
    }
}
