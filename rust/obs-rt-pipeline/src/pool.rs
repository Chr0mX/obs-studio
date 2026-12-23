//! Fixed-size frame pool. All buffers are allocated in [`FramePool::new`]; the
//! per-frame path only moves a `Frame` between a lock-free free list and a caller.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use crossbeam_queue::ArrayQueue;

use crate::frame::{Frame, PixelFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolError {
    /// Width/height are zero, odd for NV12, or the byte size overflows `usize`.
    InvalidDimensions,
    /// A pool needs at least one buffer.
    ZeroCapacity,
}

impl fmt::Display for PoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PoolError::InvalidDimensions => write!(f, "invalid frame dimensions for pixel format"),
            PoolError::ZeroCapacity => write!(f, "frame pool capacity must be at least 1"),
        }
    }
}

impl std::error::Error for PoolError {}

/// A pool of identically sized frames.
///
/// Cloning is not provided on purpose: there is one owner of the pool, and
/// buffers return to it through [`PooledFrame`]'s `Drop`.
#[derive(Debug)]
pub struct FramePool {
    free: Arc<ArrayQueue<Frame>>,
    capacity: usize,
    format: PixelFormat,
    width: u32,
    height: u32,
}

impl FramePool {
    /// Allocates `count` frames up front. After this returns, the per-frame path
    /// performs no heap allocation.
    pub fn new(format: PixelFormat, width: u32, height: u32, count: usize) -> Result<Self, PoolError> {
        if count == 0 {
            return Err(PoolError::ZeroCapacity);
        }
        let size = format
            .frame_size(width, height)
            .ok_or(PoolError::InvalidDimensions)?;
        let free = ArrayQueue::new(count);
        for _ in 0..count {
            // Capacity equals count, so this push cannot fail.
            let _ = free.push(Frame::with_capacity(format, width, height, size));
        }
        Ok(Self {
            free: Arc::new(free),
            capacity: count,
            format,
            width,
            height,
        })
    }

    /// Takes a free frame, or `None` when every buffer is in flight. A `None`
    /// is a back-pressure signal: the caller should drop the new frame rather
    /// than allocate.
    pub fn acquire(&self) -> Option<PooledFrame> {
        self.free.pop().map(|frame| PooledFrame {
            frame: Some(frame),
            free: Arc::clone(&self.free),
        })
    }

    /// Number of frames currently free.
    pub fn available(&self) -> usize {
        self.free.len()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// A frame borrowed from a [`FramePool`]. Dropping it returns the buffer to the pool.
#[derive(Debug)]
pub struct PooledFrame {
    frame: Option<Frame>,
    free: Arc<ArrayQueue<Frame>>,
}

impl Deref for PooledFrame {
    type Target = Frame;
    fn deref(&self) -> &Frame {
        // `frame` is only `None` after `Drop` has taken it.
        self.frame.as_ref().expect("PooledFrame accessed after release")
    }
}

impl DerefMut for PooledFrame {
    fn deref_mut(&mut self) -> &mut Frame {
        self.frame.as_mut().expect("PooledFrame accessed after release")
    }
}

impl Drop for PooledFrame {
    fn drop(&mut self) {
        if let Some(frame) = self.frame.take() {
            // The free list has room for every buffer the pool owns, so this
            // push always succeeds; ignoring the result is therefore safe.
            let pushed = self.free.push(frame).is_ok();
            debug_assert!(pushed, "frame pool free list overflowed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_pool_returns_none_then_recovers() {
        let pool = FramePool::new(PixelFormat::Nv12, 64, 64, 2).unwrap();
        let a = pool.acquire().unwrap();
        let b = pool.acquire().unwrap();
        assert!(pool.acquire().is_none());
        assert_eq!(pool.available(), 0);
        drop(a);
        assert_eq!(pool.available(), 1);
        assert!(pool.acquire().is_some());
        drop(b);
        assert_eq!(pool.available(), 2);
    }

    #[test]
    fn buffers_are_full_size_and_reused() {
        let pool = FramePool::new(PixelFormat::Bgra, 16, 8, 1).unwrap();
        let mut f = pool.acquire().unwrap();
        assert_eq!(f.len(), 16 * 8 * 4);
        f.data_mut()[0] = 0xAB;
        f.pts_ns = 42;
        drop(f);
        let again = pool.acquire().unwrap();
        // Same buffer comes back; contents are not cleared, by design.
        assert_eq!(again.data()[0], 0xAB);
        assert_eq!(again.len(), 16 * 8 * 4);
    }

    #[test]
    fn rejects_bad_configuration() {
        assert_eq!(
            FramePool::new(PixelFormat::Nv12, 15, 16, 4).unwrap_err(),
            PoolError::InvalidDimensions
        );
        assert_eq!(
            FramePool::new(PixelFormat::Bgra, 16, 16, 0).unwrap_err(),
            PoolError::ZeroCapacity
        );
    }
}
