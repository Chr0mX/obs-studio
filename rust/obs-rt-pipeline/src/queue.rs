//! Bounded, lock-free hand-off between the capture (producer) and encode/render
//! (consumer) threads.

use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_queue::ArrayQueue;

use crate::pool::PooledFrame;

/// Result of [`FrameQueue::push_latest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// The frame was queued without evicting anything.
    Queued,
    /// The queue was full; the oldest queued frame was evicted (its buffer went
    /// back to the pool) so the newest frame could be queued.
    EvictedOldest,
}

/// A bounded MPMC queue of pooled frames with a drop-oldest policy for the
/// producer. Live capture must never block on a slow consumer: stale frames are
/// discarded, and the discard count is exposed for monitoring.
///
/// Designed for a single producer. Several consumers may pop concurrently.
#[derive(Debug)]
pub struct FrameQueue {
    queue: ArrayQueue<PooledFrame>,
    evicted: AtomicU64,
}

impl FrameQueue {
    /// `capacity` should be no larger than the pool's frame count minus the
    /// number of frames the producer and consumer hold at once, or `acquire`
    /// will starve.
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "FrameQueue capacity must be at least 1");
        Self {
            queue: ArrayQueue::new(capacity),
            evicted: AtomicU64::new(0),
        }
    }

    /// Queues `frame`, evicting the oldest queued frame if the queue is full.
    pub fn push_latest(&self, frame: PooledFrame) -> PushOutcome {
        let mut pending = frame;
        loop {
            match self.queue.push(pending) {
                Ok(()) => return PushOutcome::Queued,
                Err(back) => {
                    pending = back;
                    // Evicting the oldest frame drops its PooledFrame, which
                    // returns the buffer to the pool.
                    if self.queue.pop().is_some() {
                        self.evicted.fetch_add(1, Ordering::Relaxed);
                        // Only the single producer pushes, so the slot we just
                        // freed cannot be taken by another producer; the retry
                        // succeeds unless a consumer raced us, in which case we
                        // loop again.
                        match self.queue.push(pending) {
                            Ok(()) => return PushOutcome::EvictedOldest,
                            Err(back) => pending = back,
                        }
                    }
                }
            }
        }
    }

    /// Takes the oldest queued frame, if any.
    pub fn pop(&self) -> Option<PooledFrame> {
        self.queue.pop()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Total frames evicted by [`push_latest`](Self::push_latest) since creation.
    pub fn evicted_count(&self) -> u64 {
        self.evicted.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::PixelFormat;
    use crate::pool::FramePool;

    #[test]
    fn evicts_oldest_when_full_and_returns_buffer_to_pool() {
        let pool = FramePool::new(PixelFormat::Bgra, 4, 4, 3).unwrap();
        let q = FrameQueue::new(2);

        for seq in 0..3u64 {
            let mut f = pool.acquire().unwrap();
            f.sequence = seq;
            let outcome = q.push_latest(f);
            if seq < 2 {
                assert_eq!(outcome, PushOutcome::Queued);
            } else {
                assert_eq!(outcome, PushOutcome::EvictedOldest);
            }
        }

        assert_eq!(q.evicted_count(), 1);
        // The evicted frame (sequence 0) went back to the pool.
        assert_eq!(pool.available(), 1);
        assert_eq!(q.pop().unwrap().sequence, 1);
        assert_eq!(q.pop().unwrap().sequence, 2);
        assert!(q.pop().is_none());
    }
}
