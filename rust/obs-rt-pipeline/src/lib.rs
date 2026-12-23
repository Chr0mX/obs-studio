//! Allocation-free building blocks for a high-framerate capture → encode pipeline.
//!
//! The crate contains no `unsafe` code and no OBS FFI.
//!
//! GPU capture (`obs-rust-capture`) uses [`mailbox()`] to hand shared textures to
//! the compositor, [`CapturePolicy`] to bound the copy rate and
//! [`LatencyHistogram`] to report p50/p99/p99.9 without allocating per sample.
//!
//! For producers that need CPU buffers there is a separate path: [`FramePool`]
//! allocates once, [`FrameQueue`] hands frames over, [`MonotonicClock`] stamps
//! them and [`FramePacer`] computes drift-free deadlines from an exact rational
//! frame rate.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod clock;
pub mod frame;
pub mod mailbox;
pub mod policy;
pub mod pool;
pub mod queue;
pub mod stats;

pub use clock::{wait_until, FramePacer, MonotonicClock, PacerError};
pub use frame::{Frame, PixelFormat};
pub use mailbox::{mailbox, Consumer, Producer};
pub use policy::CapturePolicy;
pub use pool::{FramePool, PoolError, PooledFrame};
pub use queue::{FrameQueue, PushOutcome};
pub use stats::LatencyHistogram;
