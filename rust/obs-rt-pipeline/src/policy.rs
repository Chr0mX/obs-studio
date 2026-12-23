//! Decides how long a capture thread rests between acquisitions.

/// Bounds the capture rate by what the compositor can use.
///
/// A 360 Hz desktop feeding a 60 fps canvas would otherwise copy six frames for
/// each one shown. Resting for three quarters of the output interval after a
/// copy keeps at most 4/3 copies per output frame in steady state, while leaving
/// a quarter of the interval as slack so that a display running at exactly the
/// output rate is never skipped because of ordinary present jitter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturePolicy {
    after_copy_ns: u64,
    after_idle_wake_ns: u64,
}

impl CapturePolicy {
    pub fn for_output_interval(interval_ns: u64) -> Self {
        // Guard against an uninitialised (0) or absurd interval.
        let interval = interval_ns.clamp(1_000_000, 100_000_000);
        Self {
            after_copy_ns: interval / 4 * 3,
            after_idle_wake_ns: interval / 8,
        }
    }

    /// Rest needed after an acquisition that began at `acquired_ns`.
    ///
    /// `copied` is false when the wake-up carried only pointer movement. Those
    /// rest briefly, so a high-polling-rate mouse cannot spin the thread and a
    /// real frame arriving right behind the movement is not held up.
    pub fn rest_ns(&self, copied: bool, acquired_ns: u64, now_ns: u64) -> u64 {
        let period = if copied {
            self.after_copy_ns
        } else {
            self.after_idle_wake_ns
        };
        acquired_ns.saturating_add(period).saturating_sub(now_ns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ_240: u64 = 4_166_666;

    /// Counts copies in one second of a display presenting every `display_ns`.
    fn copies_per_second(display_ns: u64, output_ns: u64) -> u64 {
        let policy = CapturePolicy::for_output_interval(output_ns);
        let (mut now, mut last_seen, mut copies) = (0u64, 0u64, 0u64);
        while now < 1_000_000_000 {
            let newest = now / display_ns;
            if newest == last_seen {
                now = (last_seen + 1) * display_ns; // block until the next present
                continue;
            }
            last_seen = newest;
            copies += 1;
            now += policy.rest_ns(true, now, now);
        }
        copies
    }

    #[test]
    fn display_at_output_rate_is_captured_in_full() {
        assert!(copies_per_second(HZ_240, HZ_240) >= 239);
    }

    #[test]
    fn fast_display_is_capped_near_output_rate() {
        let copies = copies_per_second(1_000_000_000 / 360, 1_000_000_000 / 60);
        assert!((60..=80).contains(&copies), "{copies} copies");
    }

    #[test]
    fn elapsed_time_counts_towards_the_rest() {
        let p = CapturePolicy::for_output_interval(8_000_000);
        assert_eq!(p.rest_ns(true, 1_000, 1_000), 6_000_000);
        assert_eq!(p.rest_ns(true, 1_000, 5_001_000), 1_000_000);
        assert_eq!(p.rest_ns(true, 1_000, 9_000_000), 0);
        assert_eq!(p.rest_ns(false, 1_000, 1_000), 1_000_000);
    }

    #[test]
    fn invalid_interval_is_clamped() {
        assert!(CapturePolicy::for_output_interval(0).rest_ns(true, 0, 0) > 0);
        assert!(CapturePolicy::for_output_interval(u64::MAX).rest_ns(true, 0, 0) <= 100_000_000);
    }
}
