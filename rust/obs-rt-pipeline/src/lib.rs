//! Allocation-free building blocks for a high-framerate capture → encode pipeline.
//!
//! The crate contains no `unsafe` code and no OBS FFI. It is the pure core that
//! the FFI layer will drive: frame buffers are allocated once in a [`FramePool`],
//! handed between threads through a bounded lock-free [`FrameQueue`], stamped with
//! a monotonic [`MonotonicClock`] timestamp, and paced by a [`FramePacer`] that
//! computes deadlines from an exact rational frame rate (no accumulated drift).
//! [`LatencyHistogram`] records p50/p99/p99.9 without allocating per sample.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod clock;
pub mod frame;
pub mod pool;
pub mod queue;
pub mod stats;

pub use clock::{wait_until, FramePacer, MonotonicClock, PacerError};
pub use frame::{Frame, PixelFormat};
pub use pool::{FramePool, PoolError, PooledFrame};
pub use queue::{FrameQueue, PushOutcome};
pub use stats::LatencyHistogram;
