//! Settings files with `[section]` and `name=value` lines (`util/config-file.h`).

use crate::bmem::bfree;
use crate::dstr::Dstr;
use crate::file;
use crate::lexer::{is_newline, Kind, Token, Tokens};
use crate::log::{log, shown, Level};
use crate::mem::{replace, text};
use std::ffi::{c_char, c_double, c_int, c_longlong, c_ulonglong, CStr, CString};
use std::fs::File;
use std::io::Write;
use std::ptr;
use std::sync::{Mutex, MutexGuard, PoisonError};

const SUCCESS: c_int = 0;
const FILE_NOT_FOUND: c_int = -1;
const ERROR: c_int = -2;

const OPEN_ALWAYS: c_int = 1;

extern "C" {
    fn strtoll(text: *const c_char, end: *mut *mut c_char, base: c_int) -> c_longlong;
    fn strtoull(text: *const c_char, end: *mut *mut c_char, base: c_int) -> c_ulonglong;
    fn os_strtod(text: *const c_char) -> c_double;
    fn os_dtostr(value: c_double, out: *mut c_char, size: usize) -> c_int;
    fn os_safe_replace(target: *const c_char, from: *const c_char, backup: *const c_char) -> c_int;
    fn dstr_printf(dst: *mut Dstr, format: *const c_char, ...);
}

struct Item {
    name: CString,
    value: CString,
}

struct Section {
    name: CString,
    items: Vec<Item>,
}

/// Sections in the order of the file. A name can occur more than once, as in the file:
/// the last one counts, but all are kept when saving.
#[derive(Default)]
struct Sections(Vec<Section>);

impl Sections {
    fn items(&mut self, section: &[u8]) -> Option<&mut Vec<Item>> {
        let section = self.0.iter_mut().rfind(|entry| entry.name.as_bytes() == section)?;
        Some(&mut section.items)
    }

    fn get(&self, section: &[u8], name: &[u8]) -> Option<&CStr> {
        let section = self.0.iter().rfind(|entry| entry.name.as_bytes() == section)?;
        let item = section.items.iter().rfind(|item| item.name.as_bytes() == name)?;
        Some(&item.value)
    }

    fn set(&mut self, section: &[u8], name: &[u8], value: CString) {
        if self.items(section).is_none() {
            self.0.push(Section {
                name: string(section),
                items: Vec::new(),
            });
        }
        let Some(items) = self.items(section) else { return };
        match items.iter_mut().rfind(|item| item.name.as_bytes() == name) {
            Some(item) => item.value = value,
            None => items.push(Item {
                name: string(name),
                value,
            }),
        }
    }

    fn remove(&mut self, section: &[u8], name: &[u8]) -> bool {
        let Some(items) = self.items(section) else {
            return false;
        };
        let index = items.iter().rposition(|item| item.name.as_bytes() == name);
        index.map(|index| items.remove(index)).is_some()
    }

    fn parse(&mut self, text: &[u8]) {
        let mut tokens = Tokens::new(text);
        while let Some(mut token) = after_whitespace(&mut tokens) {
            if tokens.first(token) != b'[' {
                while !is_newline(tokens.first(token)) {
                    let Some(next) = tokens.next() else { return };
                    token = next;
                }
                continue;
            }
            let start = tokens.at;
            let (name, _) = until(&mut tokens, start, Some(b']'));
            if name.is_empty() {
                return;
            }
            let name = string(name);
            let items = parse_items(&mut tokens);
            self.0.push(Section { name, items });
        }
    }

    fn write(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (index, section) in self.0.iter().enumerate() {
            if index != 0 {
                out.push(b'\n');
            }
            out.extend([b"[", section.name.as_bytes(), b"]\n"].concat());
            for item in &section.items {
                let value = replace(item.value.as_bytes(), b"\\", b"\\\\");
                let value = replace(&replace(&value, b"\r", b"\\r"), b"\n", b"\\n");
                out.extend([item.name.as_bytes(), b"=", &value, b"\n"].concat());
            }
        }
        out
    }
}

fn string(text: &[u8]) -> CString {
    // Text that is parsed or comes from C has no terminator in it.
    CString::new(text).unwrap_or_default()
}

fn after_whitespace(tokens: &mut Tokens) -> Option<Token> {
    tokens.find(|token| token.kind != Kind::Whitespace)
}

/// Text from `start` to the `end` character, which is skipped, or the end of the line.
/// Also returns false if the line ended first.
fn until<'a>(tokens: &mut Tokens<'a>, start: usize, end: Option<u8>) -> (&'a [u8], bool) {
    while let Some(token) = tokens.next() {
        let first = tokens.first(token);
        if Some(first) == end || is_newline(first) {
            return (&tokens.text[start..token.start], Some(first) == end);
        }
    }
    (&tokens.text[start..], true)
}

/// Reads the lines up to the next section.
fn parse_items(tokens: &mut Tokens) -> Vec<Item> {
    let mut items = Vec::new();
    while let Some(token) = after_whitespace(tokens) {
        match tokens.first(token) {
            b'#' => while tokens.next().is_some_and(|token| !is_newline(tokens.first(token))) {},
            b'[' => {
                tokens.at = token.start;
                break;
            }
            _ => {
                let (name, complete) = until(tokens, token.start, Some(b'='));
                if complete {
                    let start = tokens.at;
                    let (value, _) = until(tokens, start, None);
                    items.push(Item {
                        name: string(name),
                        value: unescape(value),
                    });
                }
            }
        }
    }
    items
}

fn unescape(value: &[u8]) -> CString {
    let mut out = Vec::with_capacity(value.len() + 1);
    let mut bytes = value.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        let escaped = (byte == b'\\')
            .then(|| {
                bytes
                    .next_if(|next| matches!(next, b'\\' | b'r' | b'n'))
                    .map(|next| match next {
                        b'r' => b'\r',
                        b'n' => b'\n',
                        backslash => backslash,
                    })
            })
            .flatten();
        out.push(escaped.unwrap_or(byte));
    }
    string(&out)
}

#[derive(Default)]
struct Data {
    values: Sections,
    defaults: Sections,
}

pub struct Config {
    file: Option<CString>,
    data: Mutex<Data>,
}

impl Config {
    fn new(file: Option<CString>, values: Sections) -> *mut Self {
        Box::into_raw(Box::new(Self {
            file,
            data: Mutex::new(Data {
                values,
                defaults: Sections::default(),
            }),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reads a file, or creates it if it does not exist and `create` is set.
fn load(path: &CStr, create: bool) -> Result<Sections, c_int> {
    let path = file::from_bytes(path.to_bytes());
    let mut sections = Sections::default();
    match File::open(&path) {
        Ok(file) => sections.parse(&file::read_text(file).map_err(|_| FILE_NOT_FOUND)?),
        Err(_) if create => drop(File::create(&path).map_err(|_| FILE_NOT_FOUND)?),
        Err(_) => return Err(FILE_NOT_FOUND),
    }
    Ok(sections)
}

fn save(data: &Data, path: &[u8]) -> c_int {
    let Ok(mut file) = File::create(file::from_bytes(path)) else {
        return FILE_NOT_FOUND;
    };
    let text = data.values.write();
    let mark: &[u8] = if cfg!(windows) { b"\xEF\xBB\xBF" } else { b"" };
    let written = file.write_all(&[mark, &text].concat());
    // Callers rely on a file without settings counting as a failure.
    if written.is_err() || text.is_empty() {
        return ERROR;
    }
    SUCCESS
}

/// # Safety
/// `config` must be null or a config that has not been closed. This holds for all
/// functions here.
unsafe fn get<'a>(config: *const Config) -> Option<&'a Config> {
    // SAFETY: guaranteed by the caller.
    unsafe { config.as_ref() }
}

#[no_mangle]
pub unsafe extern "C" fn config_create(path: *const c_char) -> *mut Config {
    // SAFETY: guaranteed by the caller.
    let Some(path) = (unsafe { text(path) }).map(string) else {
        return ptr::null_mut();
    };
    match File::create(file::from_bytes(path.as_bytes())) {
        Ok(_) => Config::new(Some(path), Sections::default()),
        Err(_) => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn config_open(config: *mut *mut Config, path: *const c_char, open_type: c_int) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let Some(config) = config.as_mut() else {
            return ERROR;
        };
        *config = ptr::null_mut();
        let Some(path) = text(path).map(string) else {
            return FILE_NOT_FOUND;
        };
        match load(&path, open_type == OPEN_ALWAYS) {
            Ok(values) => {
                *config = Config::new(Some(path), values);
                SUCCESS
            }
            Err(code) => code,
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn config_open_string(config: *mut *mut Config, contents: *const c_char) -> c_int {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let Some(config) = config.as_mut() else {
            return ERROR;
        };
        let mut values = Sections::default();
        values.parse(text(contents).unwrap_or_default());
        *config = Config::new(None, values);
    }
    SUCCESS
}

#[no_mangle]
pub unsafe extern "C" fn config_open_defaults(config: *mut Config, path: *const c_char) -> c_int {
    // SAFETY: guaranteed by the caller.
    let (config, path) = unsafe { (get(config), text(path)) };
    let Some(config) = config else {
        return ERROR;
    };
    let Some(path) = path.map(string) else {
        return FILE_NOT_FOUND;
    };
    match load(&path, false) {
        Ok(mut sections) => {
            config.lock().defaults.0.append(&mut sections.0);
            SUCCESS
        }
        Err(code) => code,
    }
}

#[no_mangle]
pub unsafe extern "C" fn config_save(config: *mut Config) -> c_int {
    // SAFETY: guaranteed by the caller.
    let Some((config, path)) = unsafe { get(config) }.and_then(|config| Some((config, config.file.as_ref()?))) else {
        return ERROR;
    };
    save(&config.lock(), path.as_bytes())
}

/// Writes a temporary file, then puts it in place of the config file.
#[no_mangle]
pub unsafe extern "C" fn config_save_safe(
    config: *mut Config,
    temp_extension: *const c_char,
    backup_extension: *const c_char,
) -> c_int {
    // SAFETY: guaranteed by the caller.
    let (config, temp, backup) = unsafe { (get(config), text(temp_extension), text(backup_extension)) };
    let Some(temp) = temp.filter(|extension| !extension.is_empty()) else {
        log(Level::Error, "config_save_safe: invalid temporary extension specified");
        return ERROR;
    };
    let Some((config, path)) = config.and_then(|config| Some((config, config.file.as_ref()?))) else {
        return ERROR;
    };
    let with_extension = |extension: &[u8]| {
        let dot: &[u8] = if extension.starts_with(b".") { b"" } else { b"." };
        string(&[path.as_bytes(), dot, extension].concat())
    };
    let temp = with_extension(temp);
    let backup = backup.filter(|extension| !extension.is_empty()).map(with_extension);

    let data = config.lock();
    let result = save(&data, temp.as_bytes());
    if result != SUCCESS {
        let name = shown(temp.as_bytes()).into_owned();
        log(Level::Error, format!("config_save_safe: failed to write to {name}"));
        return result;
    }
    // SAFETY: the names are terminated, and a missing backup name is null.
    let replaced = unsafe {
        os_safe_replace(
            path.as_ptr(),
            temp.as_ptr(),
            backup.as_ref().map_or(ptr::null(), |backup| backup.as_ptr()),
        )
    };
    if replaced == 0 {
        SUCCESS
    } else {
        ERROR
    }
}

#[no_mangle]
pub unsafe extern "C" fn config_close(config: *mut Config) {
    if !config.is_null() {
        // SAFETY: it came from `Config::new`.
        drop(unsafe { Box::from_raw(config) });
    }
}

#[no_mangle]
pub unsafe extern "C" fn config_num_sections(config: *mut Config) -> usize {
    // SAFETY: guaranteed by the caller.
    unsafe { get(config) }.map_or(0, |config| config.lock().values.0.len())
}

#[no_mangle]
pub unsafe extern "C" fn config_get_section(config: *mut Config, index: usize) -> *const c_char {
    // SAFETY: guaranteed by the caller.
    unsafe { get(config) }
        .and_then(|config| config.lock().values.0.get(index).map(|section| section.name.as_ptr()))
        .unwrap_or(ptr::null())
}

/// # Safety
/// As for `get`. The names must be null or terminated.
unsafe fn set(config: *mut Config, section: *const c_char, name: *const c_char, value: CString, default: bool) {
    // SAFETY: guaranteed by the caller.
    let (Some(config), Some(section), Some(name)) = (unsafe { (get(config), text(section), text(name)) }) else {
        return;
    };
    let mut data = config.lock();
    if default {
        // A default also becomes the value, unless there is one.
        if data.values.get(section, name).is_none() {
            data.values.set(section, name, value.clone());
        }
        data.defaults.set(section, name, value);
    } else {
        data.values.set(section, name, value);
    }
}

/// Returns a value, which stays valid until it is changed.
///
/// # Safety
/// As for `set`.
unsafe fn value(config: *mut Config, section: *const c_char, name: *const c_char, default_only: bool) -> *const c_char {
    // SAFETY: guaranteed by the caller.
    let (Some(config), Some(section), Some(name)) = (unsafe { (get(config), text(section), text(name)) }) else {
        return ptr::null();
    };
    let data = config.lock();
    let own = || data.values.get(section, name);
    (!default_only)
        .then(own)
        .flatten()
        .or_else(|| data.defaults.get(section, name))
        .map_or(ptr::null(), CStr::as_ptr)
}

/// # Safety
/// `value` must be null or terminated. This holds for the conversions below.
unsafe fn text_value(value: *const c_char) -> CString {
    // SAFETY: guaranteed by the caller.
    string(unsafe { text(value) }.unwrap_or_default())
}

/// Splits off `0x`, which selects hexadecimal.
unsafe fn number(value: *const c_char) -> Option<(*const c_char, c_int)> {
    // SAFETY: guaranteed by the caller. After the prefix comes at least the terminator.
    unsafe {
        let hexadecimal = text(value).filter(|text| !text.is_empty())?.starts_with(b"0x");
        Some(if hexadecimal { (value.add(2), 16) } else { (value, 10) })
    }
}

unsafe fn to_int(value: *const c_char) -> i64 {
    // SAFETY: the number is terminated.
    unsafe { number(value).map_or(0, |(digits, base)| strtoll(digits, ptr::null_mut(), base)) }
}

unsafe fn to_uint(value: *const c_char) -> u64 {
    // SAFETY: the number is terminated.
    unsafe { number(value).map_or(0, |(digits, base)| strtoull(digits, ptr::null_mut(), base)) }
}

unsafe fn to_bool(value: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe { text(value).is_some_and(|text| text.eq_ignore_ascii_case(b"true")) || to_uint(value) != 0 }
}

unsafe fn to_double(value: *const c_char) -> c_double {
    if value.is_null() {
        return 0.0;
    }
    // SAFETY: guaranteed by the caller.
    unsafe { os_strtod(value) }
}

/// With all the digits it takes to read the same value back.
fn exact(value: c_double) -> CString {
    let mut out = [0; 64];
    // SAFETY: the size is that of the buffer.
    unsafe { os_dtostr(value, out.as_mut_ptr(), out.len()) };
    out[out.len() - 1] = 0;
    // SAFETY: the buffer is terminated.
    unsafe { CStr::from_ptr(out.as_ptr()) }.into()
}

/// With up to six digits.
fn short(value: c_double) -> CString {
    let mut out = Dstr::new();
    // SAFETY: the format takes one double. The result is null or terminated.
    unsafe {
        dstr_printf(&mut out, c"%g".as_ptr(), value);
        let raw = out.into_raw();
        let copy = text_value(raw);
        bfree(raw.cast());
        copy
    }
}

fn boolean(value: bool) -> CString {
    if value { c"true" } else { c"false" }.into()
}

fn integer(value: impl ToString) -> CString {
    string(value.to_string().as_bytes())
}

macro_rules! setters {
    ($([default = $default:literal] $($name:ident($type:ty) = $convert:expr;)*)*) => { $($(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            config: *mut Config,
            section: *const c_char,
            name: *const c_char,
            value: $type,
        ) {
            // SAFETY: guaranteed by the caller.
            #[allow(clippy::redundant_closure_call)]
            unsafe { set(config, section, name, ($convert)(value), $default) }
        }
    )*)* };
}

setters! {
    [default = false]
    config_set_string(*const c_char) = |value| text_value(value);
    config_set_int(i64) = integer;
    config_set_uint(u64) = integer;
    config_set_bool(bool) = boolean;
    config_set_double(c_double) = exact;
    [default = true]
    config_set_default_string(*const c_char) = |value| text_value(value);
    config_set_default_int(i64) = integer;
    config_set_default_uint(u64) = integer;
    config_set_default_bool(bool) = boolean;
    config_set_default_double(c_double) = short;
}

macro_rules! getters {
    ($([default = $default:literal] $($name:ident -> $type:ty = $convert:expr;)*)*) => { $($(
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            config: *mut Config,
            section: *const c_char,
            name: *const c_char,
        ) -> $type {
            // SAFETY: guaranteed by the caller.
            #[allow(clippy::redundant_closure_call)]
            unsafe { ($convert)(value(config, section, name, $default)) }
        }
    )*)* };
}

getters! {
    [default = false]
    config_get_string -> *const c_char = |value| value;
    config_get_int -> i64 = |value| to_int(value);
    config_get_uint -> u64 = |value| to_uint(value);
    config_get_bool -> bool = |value| to_bool(value);
    config_get_double -> c_double = |value| to_double(value);
    [default = true]
    config_get_default_string -> *const c_char = |value| value;
    config_get_default_int -> i64 = |value| to_int(value);
    config_get_default_uint -> u64 = |value| to_uint(value);
    config_get_default_bool -> bool = |value| to_bool(value);
    config_get_default_double -> c_double = |value| to_double(value);
    config_has_default_value -> bool = |value: *const c_char| !value.is_null();
}

#[no_mangle]
pub unsafe extern "C" fn config_has_user_value(
    config: *mut Config,
    section: *const c_char,
    name: *const c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe {
        get(config)
            .zip(text(section).zip(text(name)))
            .is_some_and(|(config, (section, name))| config.lock().values.get(section, name).is_some())
    }
}

#[no_mangle]
pub unsafe extern "C" fn config_remove_value(config: *mut Config, section: *const c_char, name: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe {
        get(config)
            .zip(text(section).zip(text(name)))
            .is_some_and(|(config, (section, name))| config.lock().values.remove(section, name))
    }
}
