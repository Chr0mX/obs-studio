//! Monotonic timestamps and drift-free frame pacing.
//!
//! Every timestamp in the pipeline (video PTS, audio PTS, pacing deadlines) must
//! come from one [`MonotonicClock`] so that A/V sync is judged on a single
//! timeline. Wall-clock time (`SystemTime`) can step backwards and is not used.

use std::fmt;
use std::thread;
use std::time::{Duration, Instant};

/// Nanoseconds since the clock's origin, from [`Instant`] (monotonic).
#[derive(Debug, Clone, Copy)]
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    pub fn new() -> Self {
        Self { origin: Instant::now() }
    }

    /// Nanoseconds elapsed since the clock was created. Saturates at `u64::MAX`
    /// (about 584 years), so it never wraps.
    pub fn now_ns(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacerError {
    ZeroNumerator,
    ZeroDenominator,
}

impl fmt::Display for PacerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PacerError::ZeroNumerator => write!(f, "frame rate numerator must be non-zero"),
            PacerError::ZeroDenominator => write!(f, "frame rate denominator must be non-zero"),
        }
    }
}

impl std::error::Error for PacerError {}

/// Produces frame deadlines at an exact rational rate `fps_num / fps_den`.
///
/// Deadline `n` is `origin + n * fps_den / fps_num` seconds, computed from the
/// index each time. Adding a rounded period (for example 4_166_667 ns for
/// 240 fps) instead would drift by one nanosecond per frame and eventually
/// shift a frame boundary. 59.94 fps is `60000 / 1001`, which is exact here.
#[derive(Debug, Clone)]
pub struct FramePacer {
    fps_num: u64,
    fps_den: u64,
    origin_ns: u64,
    next_index: u64,
}

impl FramePacer {
    pub fn new(fps_num: u64, fps_den: u64, origin_ns: u64) -> Result<Self, PacerError> {
        if fps_num == 0 {
            return Err(PacerError::ZeroNumerator);
        }
        if fps_den == 0 {
            return Err(PacerError::ZeroDenominator);
        }
        Ok(Self {
            fps_num,
            fps_den,
            origin_ns,
            next_index: 0,
        })
    }

    /// Deadline of slot `index`, in nanoseconds on the same clock as `origin_ns`.
    /// Saturates instead of overflowing.
    pub fn deadline_ns(&self, index: u64) -> u64 {
        // index * den * 1e9 can exceed u64, so compute in u128.
        let offset = (index as u128) * (self.fps_den as u128) * 1_000_000_000u128
            / (self.fps_num as u128);
        let total = (self.origin_ns as u128).saturating_add(offset);
        u64::try_from(total).unwrap_or(u64::MAX)
    }

    /// Returns the next slot's deadline and advances the pacer.
    pub fn next_deadline(&mut self) -> u64 {
        let d = self.deadline_ns(self.next_index);
        self.next_index = self.next_index.saturating_add(1);
        d
    }

    /// Index of the next slot to be returned by [`next_deadline`](Self::next_deadline).
    pub fn next_index(&self) -> u64 {
        self.next_index
    }

    /// Skips slots whose deadlines have already passed at `now_ns`, so a stall
    /// does not produce a burst of back-to-back frames. Returns how many slots
    /// were skipped.
    pub fn skip_past(&mut self, now_ns: u64) -> u64 {
        let mut skipped = 0u64;
        while self.deadline_ns(self.next_index) < now_ns {
            self.next_index = self.next_index.saturating_add(1);
            skipped += 1;
            if self.next_index == u64::MAX {
                break;
            }
        }
        skipped
    }
}

/// Waits until `clock` reaches `deadline_ns`.
///
/// Sleeps for the bulk of the wait and busy-waits only the last 200 µs. The spin
/// window trades a little CPU for timing precision; the sleep granularity of the
/// OS (about 1 ms on default Windows timers, 1 µs-ish on Linux) decides how much
/// of the wait is spent spinning. On Windows, raise the timer resolution in the
/// FFI layer (`timeBeginPeriod(1)` or a high-resolution waitable timer) before
/// relying on this.
pub fn wait_until(clock: &MonotonicClock, deadline_ns: u64) {
    const SPIN_WINDOW_NS: u64 = 200_000;
    loop {
        let now = clock.now_ns();
        if now >= deadline_ns {
            return;
        }
        let remaining = deadline_ns - now;
        if remaining > SPIN_WINDOW_NS {
            thread::sleep(Duration::from_nanos(remaining - SPIN_WINDOW_NS));
        } else {
            std::hint::spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_rate() {
        assert_eq!(FramePacer::new(0, 1, 0).unwrap_err(), PacerError::ZeroNumerator);
        assert_eq!(FramePacer::new(60, 0, 0).unwrap_err(), PacerError::ZeroDenominator);
    }

    #[test]
    fn deadlines_are_exact_for_240_fps() {
        let p = FramePacer::new(240, 1, 0).unwrap();
        assert_eq!(p.deadline_ns(0), 0);
        assert_eq!(p.deadline_ns(1), 4_166_666);
        // 240 slots is exactly one second: no accumulated error.
        assert_eq!(p.deadline_ns(240), 1_000_000_000);
    }

    #[test]
    fn ntsc_rate_does_not_drift() {
        let p = FramePacer::new(60_000, 1_001, 0).unwrap();
        // 60000 frames of 60000/1001 fps span exactly 1001 seconds.
        assert_eq!(p.deadline_ns(60_000), 1_001_000_000_000);
    }

    #[test]
    fn origin_is_added_and_saturates() {
        let p = FramePacer::new(1, 1, 5).unwrap();
        assert_eq!(p.deadline_ns(1), 1_000_000_005);
        let big = FramePacer::new(1, 1, u64::MAX).unwrap();
        assert_eq!(big.deadline_ns(1), u64::MAX);
    }

    #[test]
    fn next_deadline_advances_and_skip_past_drops_late_slots() {
        let mut p = FramePacer::new(100, 1, 0).unwrap(); // 10 ms period
        assert_eq!(p.next_deadline(), 0);
        assert_eq!(p.next_deadline(), 10_000_000);
        // Stall: now is 35 ms. Slots at 20 ms and 30 ms are late; 40 ms is not.
        let skipped = p.skip_past(35_000_000);
        assert_eq!(skipped, 2);
        assert_eq!(p.next_deadline(), 40_000_000);
    }

    #[test]
    fn clock_is_monotonic() {
        let c = MonotonicClock::new();
        let a = c.now_ns();
        let b = c.now_ns();
        assert!(b >= a);
    }
}
