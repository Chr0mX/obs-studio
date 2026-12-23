//! Reading and writing through a common interface (`util/serializer.h`): to memory, to
//! files, and to files from a separate thread.

use crate::file;
use crate::log::{log, Level};
use crate::mem::{text, Array};
use std::ffi::{c_char, c_int, c_void};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::{ptr, slice};

#[repr(C)]
pub struct Serializer {
    pub data: *mut c_void,
    pub read: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> usize>,
    pub write: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> usize>,
    pub seek: Option<unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64>,
    pub get_pos: Option<unsafe extern "C" fn(*mut c_void) -> i64>,
}

pub const SEEK_START: c_int = 0;
pub const SEEK_CURRENT: c_int = 1;
pub const SEEK_END: c_int = 2;

#[repr(C)]
pub struct ArrayOutput {
    bytes: Array<u8>,
    position: usize,
}

unsafe extern "C" fn array_write(output: *mut c_void, data: *const c_void, size: usize) -> usize {
    // SAFETY: guaranteed by the caller.
    let (output, data) = unsafe { (&mut *output.cast::<ArrayOutput>(), crate::bytes(data.cast(), size)) };
    let start = output.position.min(output.bytes.len());
    let (over, new) = data.split_at(data.len().min(output.bytes.len() - start));
    output.bytes.as_mut_slice()[start..][..over.len()].copy_from_slice(over);
    if !new.is_empty() {
        output.bytes.extend(new);
    }
    output.position += size;
    size
}

/// Returns the size and not the position, which users of the interface expect.
unsafe extern "C" fn array_size(output: *mut c_void) -> i64 {
    // SAFETY: guaranteed by the caller.
    unsafe { (*output.cast::<ArrayOutput>()).bytes.len() as i64 }
}

unsafe extern "C" fn array_seek(output: *mut c_void, offset: i64, origin: c_int) -> i64 {
    // SAFETY: guaranteed by the caller.
    let output = unsafe { &mut *output.cast::<ArrayOutput>() };
    let offset = offset as usize;
    let position = match origin {
        SEEK_START => offset,
        SEEK_CURRENT => output.position.wrapping_add(offset),
        SEEK_END => output.bytes.len().wrapping_sub(offset),
        _ => 0,
    };
    // Also covers positions before the start, which wrap around
    if position > output.bytes.len() {
        return -1;
    }
    output.position = position;
    position as i64
}

#[no_mangle]
pub unsafe extern "C" fn array_output_serializer_init(serializer: *mut Serializer, output: *mut ArrayOutput) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        output.write(ArrayOutput {
            bytes: Array::new(),
            position: 0,
        });
        serializer.write(Serializer {
            data: output.cast(),
            read: None,
            write: Some(array_write),
            seek: Some(array_seek),
            get_pos: Some(array_size),
        });
    }
}

#[no_mangle]
pub unsafe extern "C" fn array_output_serializer_free(output: *mut ArrayOutput) {
    // SAFETY: guaranteed by the caller.
    unsafe { (*output).bytes.free() }
}

/// Keeps the memory for the next use.
#[no_mangle]
pub unsafe extern "C" fn array_output_serializer_reset(output: *mut ArrayOutput) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        (*output).bytes.clear();
        (*output).position = 0;
    }
}

fn seek(file: &mut impl Seek, offset: i64, origin: c_int) -> i64 {
    let to = match origin {
        SEEK_CURRENT => SeekFrom::Current(offset),
        SEEK_END => SeekFrom::End(offset),
        _ => match offset.try_into() {
            Ok(offset) => SeekFrom::Start(offset),
            Err(_) => return -1,
        },
    };
    file.seek(to).map_or(-1, |position| position as i64)
}

fn position(file: &mut impl Seek) -> i64 {
    file.stream_position().map_or(-1, |position| position as i64)
}

type Input = BufReader<File>;

unsafe extern "C" fn input_read(input: *mut c_void, out: *mut c_void, size: usize) -> usize {
    // SAFETY: guaranteed by the caller.
    let (input, out) = unsafe {
        (
            &mut *input.cast::<Input>(),
            slice::from_raw_parts_mut(out.cast::<u8>(), size),
        )
    };
    let mut done = 0;
    while done < size {
        match input.read(&mut out[done..]) {
            Ok(0) => break,
            Ok(count) => done += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    done
}

unsafe extern "C" fn input_seek(input: *mut c_void, offset: i64, origin: c_int) -> i64 {
    // SAFETY: guaranteed by the caller.
    seek(unsafe { &mut *input.cast::<Input>() }, offset, origin)
}

unsafe extern "C" fn input_position(input: *mut c_void) -> i64 {
    // SAFETY: guaranteed by the caller.
    position(unsafe { &mut *input.cast::<Input>() })
}

#[no_mangle]
pub unsafe extern "C" fn file_input_serializer_init(serializer: *mut Serializer, path: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let Some(file) = file::path(path).and_then(|path| File::open(path).ok()) else {
            (*serializer).data = ptr::null_mut();
            return false;
        };
        serializer.write(Serializer {
            data: Box::into_raw(Box::new(BufReader::new(file))).cast(),
            read: Some(input_read),
            write: None,
            seek: Some(input_seek),
            get_pos: Some(input_position),
        });
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn file_input_serializer_free(serializer: *mut Serializer) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        if !(*serializer).data.is_null() {
            drop(Box::from_raw((*serializer).data.cast::<Input>()));
        }
    }
}

struct Output {
    file: BufWriter<File>,
    /// Names of the temporary and the final file, if it is to be replaced at the end
    replace: Option<(PathBuf, PathBuf)>,
}

unsafe extern "C" fn output_write(output: *mut c_void, data: *const c_void, size: usize) -> usize {
    // SAFETY: guaranteed by the caller.
    let (output, data) = unsafe { (&mut *output.cast::<Output>(), crate::bytes(data.cast(), size)) };
    output.file.write_all(data).map_or(0, |()| size)
}

unsafe extern "C" fn output_seek(output: *mut c_void, offset: i64, origin: c_int) -> i64 {
    // SAFETY: guaranteed by the caller.
    seek(unsafe { &mut (*output.cast::<Output>()).file }, offset, origin)
}

unsafe extern "C" fn output_position(output: *mut c_void) -> i64 {
    // SAFETY: guaranteed by the caller.
    position(unsafe { &mut (*output.cast::<Output>()).file })
}

/// # Safety
/// `serializer` must be valid for writing.
unsafe fn init_output(serializer: *mut Serializer, path: PathBuf, target: Option<PathBuf>) -> bool {
    let Ok(file) = File::create(&path) else {
        return false;
    };
    let output = Output {
        file: BufWriter::new(file),
        replace: target.map(|target| (path, target)),
    };
    // SAFETY: guaranteed by the caller.
    unsafe {
        serializer.write(Serializer {
            data: Box::into_raw(Box::new(output)).cast(),
            read: None,
            write: Some(output_write),
            seek: Some(output_seek),
            get_pos: Some(output_position),
        });
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn file_output_serializer_init(serializer: *mut Serializer, path: *const c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe { file::path(path).is_some_and(|path| init_output(serializer, path, None)) }
}

/// Writes to a file with another extension, which replaces the real one at the end.
#[no_mangle]
pub unsafe extern "C" fn file_output_serializer_init_safe(
    serializer: *mut Serializer,
    path: *const c_char,
    temp_extension: *const c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let (Some(path), Some(extension @ [first, ..])) = (text(path), text(temp_extension)) else {
            return false;
        };
        let dot: &[u8] = if *first == b'.' { b"" } else { b"." };
        let temp = file::from_bytes(&[path, dot, extension].concat());
        init_output(serializer, temp, Some(file::from_bytes(path)))
    }
}

fn finish(output: Output) -> io::Result<()> {
    // Closes the file, which Windows needs before it can be renamed
    drop(output.file.into_inner().map_err(io::IntoInnerError::into_error)?);
    output.replace.map_or(Ok(()), |(temp, target)| fs::rename(temp, target))
}

#[no_mangle]
pub unsafe extern "C" fn file_output_serializer_free(serializer: *mut Serializer) {
    // SAFETY: guaranteed by the caller.
    let data = unsafe { (*serializer).data };
    if data.is_null() {
        return;
    }
    // SAFETY: `init_output` created it.
    if let Err(error) = finish(*unsafe { Box::from_raw(data.cast::<Output>()) }) {
        log(Level::Error, format!("Error finishing a file: {error}"));
    }
}
