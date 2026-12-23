//! Writes files from a separate thread (`util/buffered-file-serializer.h`), so that slow
//! disks do not hold up recording.
//!
//! Data is collected in blocks. The thread takes whole blocks, so each byte is copied
//! once, and the disk sees few and large writes.

use crate::file;
use crate::log::{log, shown, Level};
use crate::mem::text;
use crate::serializer::{Serializer, SEEK_CURRENT, SEEK_END, SEEK_START};
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::{mem, ptr};

const DEFAULT_BUFFER_SIZE: usize = 256 << 20;
const DEFAULT_BLOCK_SIZE: usize = 1 << 20;
/// A block with less than this waits for more data.
const MIN_WRITE: usize = 64 << 10;
/// Empty blocks that are kept for reuse
const MAX_SPARE: usize = 8;

/// Consecutive bytes of the file.
#[derive(Default)]
struct Block {
    offset: u64,
    data: Vec<u8>,
}

#[derive(Default)]
struct State {
    blocks: VecDeque<Block>,
    spare: Vec<Vec<u8>>,
    /// Bytes in all blocks
    buffered: usize,
    position: u64,
    /// Someone waits for room, which needs even a small block to be written.
    full: bool,
    closing: bool,
    failed: bool,
}

struct Shared {
    state: Mutex<State>,
    /// There is something to write, or the file is to be closed.
    work: Condvar,
    /// There is room for more, or writing failed.
    room: Condvar,
    buffer_size: usize,
    block_size: usize,
}

impl State {
    /// Whether the first block is worth writing now.
    fn ready(&self) -> bool {
        self.blocks.len() > 1 || self.blocks.front().is_some_and(|block| block.data.len() >= MIN_WRITE)
    }

    /// Appends as much as fits into one block. Returns how much that was.
    fn append(&mut self, data: &[u8], block_size: usize) -> usize {
        let continues = self.blocks.back().is_some_and(|block| {
            block.offset + block.data.len() as u64 == self.position && block.data.len() < block_size
        });
        if !continues {
            self.blocks.push_back(Block {
                offset: self.position,
                data: self.spare.pop().unwrap_or_default(),
            });
        }
        let Some(block) = self.blocks.back_mut() else { return 0 };
        let count = data.len().min(block_size - block.data.len());
        block.data.extend_from_slice(&data[..count]);
        self.buffered += count;
        self.position = self.position.wrapping_add(count as u64);
        count
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns false if the data can no longer be written.
    fn write(&self, mut data: &[u8]) -> bool {
        let mut state = self.lock();
        while !data.is_empty() {
            let wanted = data.len().min(self.block_size);
            while !state.failed && state.buffered != 0 && state.buffered + wanted > self.buffer_size {
                state.full = true;
                self.work.notify_one();
                state = self.room.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
            if state.failed {
                return false;
            }
            data = &data[state.append(data, self.block_size)..];
        }
        if state.ready() {
            self.work.notify_one();
        }
        true
    }

    fn seek(&self, offset: i64, origin: c_int) -> i64 {
        let mut state = self.lock();
        if state.failed {
            return -1;
        }
        state.position = match origin {
            SEEK_START => offset as u64,
            SEEK_CURRENT => state.position.wrapping_add(offset as u64),
            // Relative to the position, as it has always been
            SEEK_END => state.position.wrapping_sub(offset as u64),
            _ => state.position,
        };
        state.position as i64
    }

    fn position(&self) -> i64 {
        let state = self.lock();
        if state.failed {
            -1
        } else {
            state.position as i64
        }
    }

    /// The next block to write, or `None` once everything is written and the file closes.
    fn next_block(&self) -> Option<Block> {
        let mut state = self.lock();
        while !(state.ready() || state.closing || state.full && !state.blocks.is_empty()) {
            state = self.work.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        state.full = false;
        state.blocks.pop_front()
    }

    fn run(&self, mut file: File) -> io::Result<()> {
        let mut position = 0;
        while let Some(mut block) = self.next_block() {
            if block.offset != position {
                file.seek(SeekFrom::Start(block.offset))?;
            }
            file.write_all(&block.data)?;
            position = block.offset + block.data.len() as u64;

            let mut state = self.lock();
            state.buffered -= block.data.len();
            if state.spare.len() < MAX_SPARE {
                block.data.clear();
                state.spare.push(block.data);
            }
            drop(state);
            self.room.notify_all();
        }
        Ok(())
    }

    fn fail(&self) {
        let mut state = self.lock();
        state.failed = true;
        state.blocks.clear();
        state.buffered = 0;
        drop(state);
        self.room.notify_all();
    }
}

struct Output {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

unsafe extern "C" fn output_write(output: *mut c_void, data: *const c_void, size: usize) -> usize {
    // SAFETY: guaranteed by the caller.
    let (output, data) = unsafe { (&*output.cast::<Output>(), crate::bytes(data.cast(), size)) };
    if output.shared.write(data) {
        size
    } else {
        0
    }
}

unsafe extern "C" fn output_seek(output: *mut c_void, offset: i64, origin: c_int) -> i64 {
    // SAFETY: guaranteed by the caller.
    unsafe { &*output.cast::<Output>() }.shared.seek(offset, origin)
}

unsafe extern "C" fn output_position(output: *mut c_void) -> i64 {
    // SAFETY: guaranteed by the caller.
    unsafe { &*output.cast::<Output>() }.shared.position()
}

#[no_mangle]
pub unsafe extern "C" fn buffered_file_serializer_init_defaults(
    serializer: *mut Serializer,
    path: *const c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    unsafe { buffered_file_serializer_init(serializer, path, 0, 0) }
}

/// Sizes of 0 stand for the defaults.
#[no_mangle]
pub unsafe extern "C" fn buffered_file_serializer_init(
    serializer: *mut Serializer,
    path: *const c_char,
    max_bufsize: usize,
    chunk_size: usize,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let Some(name) = (unsafe { text(path) }) else {
        return false;
    };
    let Ok(file) = File::create(file::from_bytes(name)) else {
        return false;
    };
    let or_default = |size, default| if size == 0 { default } else { size };
    let shared = Arc::new(Shared {
        state: Mutex::default(),
        work: Condvar::new(),
        room: Condvar::new(),
        buffer_size: or_default(max_bufsize, DEFAULT_BUFFER_SIZE),
        block_size: or_default(chunk_size, DEFAULT_BLOCK_SIZE),
    });
    let thread = thread::Builder::new().name("buffered writer i/o thread".into()).spawn({
        let shared = Arc::clone(&shared);
        let name = shown(name).into_owned();
        move || {
            if let Err(error) = shared.run(file) {
                log(Level::Error, format!("Error writing to '{name}': {error}"));
                shared.fail();
            }
        }
    });
    let Ok(thread) = thread else {
        return false;
    };
    let output = Output {
        shared,
        thread: Some(thread),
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

/// Writes what is left and closes the file.
#[no_mangle]
pub unsafe extern "C" fn buffered_file_serializer_free(serializer: *mut Serializer) {
    // SAFETY: guaranteed by the caller.
    let data = mem::replace(unsafe { &mut (*serializer).data }, ptr::null_mut());
    if data.is_null() {
        return;
    }
    // SAFETY: `buffered_file_serializer_init` created it.
    let mut output = unsafe { Box::from_raw(data.cast::<Output>()) };
    output.shared.lock().closing = true;
    output.shared.work.notify_one();
    if let Some(thread) = output.thread.take() {
        // Errors have been logged, and the thread does not panic.
        let _ = thread.join();
    }
}
