//! Fixed-memory latency histogram for p50/p99/p99.9 reporting.
//!
//! Buckets are log-linear: 8 sub-buckets per power of two, so the reported
//! percentile is within 12.5% of the true value and the table is 512 counters.
//! Recording is O(1), allocation-free, and needs no lock when each thread owns
//! its own histogram and they are merged at the end.

const SUB_BITS: u32 = 3;
const SUB: u64 = 1 << SUB_BITS; // 8
const BUCKETS: usize = 512;

#[derive(Debug, Clone)]
pub struct LatencyHistogram {
    counts: [u64; BUCKETS],
    total: u64,
    max_ns: u64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl LatencyHistogram {
    pub fn new() -> Self {
        Self {
            counts: [0; BUCKETS],
            total: 0,
            max_ns: 0,
        }
    }

    fn bucket_of(v: u64) -> usize {
        if v < SUB {
            return v as usize;
        }
        let e = 63 - v.leading_zeros(); // floor(log2 v), >= 3 here
        let sub = (v >> (e - SUB_BITS)) & (SUB - 1);
        (SUB as usize) + ((e - SUB_BITS) as usize) * (SUB as usize) + sub as usize
    }

    /// Inclusive upper bound of bucket `idx`.
    fn bucket_upper(idx: usize) -> u64 {
        if (idx as u64) < SUB {
            return idx as u64;
        }
        let k = idx - SUB as usize;
        let e = (k / SUB as usize) as u32 + SUB_BITS;
        let sub = (k % SUB as usize) as u64;
        let width = 1u64 << (e - SUB_BITS);
        let lower = (1u64 << e) + (sub << (e - SUB_BITS));
        lower.saturating_add(width - 1)
    }

    /// Records one sample in nanoseconds.
    pub fn record(&mut self, ns: u64) {
        let idx = Self::bucket_of(ns);
        self.counts[idx] += 1;
        self.total += 1;
        if ns > self.max_ns {
            self.max_ns = ns;
        }
    }

    pub fn count(&self) -> u64 {
        self.total
    }

    pub fn max_ns(&self) -> u64 {
        self.max_ns
    }

    /// Adds another histogram's samples to this one.
    pub fn merge(&mut self, other: &LatencyHistogram) {
        for (a, b) in self.counts.iter_mut().zip(other.counts.iter()) {
            *a += *b;
        }
        self.total += other.total;
        self.max_ns = self.max_ns.max(other.max_ns);
    }

    /// Value at percentile `p` in `[0.0, 100.0]`, as the upper bound of the
    /// bucket holding that rank, capped at the observed maximum. `None` when empty
    /// or when `p` is not a finite number in range.
    pub fn percentile(&self, p: f64) -> Option<u64> {
        if self.total == 0 || !p.is_finite() || !(0.0..=100.0).contains(&p) {
            return None;
        }
        // Rank is 1-based: the smallest count whose cumulative share reaches p.
        let rank = ((p / 100.0) * self.total as f64).ceil().max(1.0) as u64;
        let mut seen = 0u64;
        for (idx, &c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                return Some(Self::bucket_upper(idx).min(self.max_ns));
            }
        }
        Some(self.max_ns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_values_are_exact() {
        for v in 0..8u64 {
            assert_eq!(LatencyHistogram::bucket_of(v), v as usize);
            assert_eq!(LatencyHistogram::bucket_upper(v as usize), v);
        }
    }

    #[test]
    fn every_value_falls_inside_its_bucket() {
        let samples = [8u64, 9, 15, 16, 1000, 4_166_666, 1_000_000_000, u64::MAX / 2, u64::MAX];
        for &v in &samples {
            let idx = LatencyHistogram::bucket_of(v);
            assert!(idx < BUCKETS, "index out of range for {v}");
            let upper = LatencyHistogram::bucket_upper(idx);
            assert!(v <= upper, "{v} above bucket upper {upper}");
            // Bucket width is at most 1/8 of its lower bound, so the error bound holds.
            if idx > 0 {
                let prev_upper = LatencyHistogram::bucket_upper(idx - 1);
                assert!(v > prev_upper, "{v} not above previous bucket {prev_upper}");
            }
        }
    }

    #[test]
    fn percentiles_track_a_known_distribution() {
        let mut h = LatencyHistogram::new();
        for v in 1..=1000u64 {
            h.record(v * 1_000); // 1 µs .. 1 ms
        }
        let p50 = h.percentile(50.0).unwrap() as f64;
        let p99 = h.percentile(99.0).unwrap() as f64;
        assert!((p50 - 500_000.0).abs() / 500_000.0 <= 0.125, "p50 = {p50}");
        assert!((p99 - 990_000.0).abs() / 990_000.0 <= 0.125, "p99 = {p99}");
        assert_eq!(h.percentile(100.0), Some(1_000_000));
    }

    #[test]
    fn empty_and_invalid_queries_return_none() {
        let mut h = LatencyHistogram::new();
        assert_eq!(h.percentile(50.0), None);
        h.record(10);
        assert_eq!(h.percentile(f64::NAN), None);
        assert_eq!(h.percentile(101.0), None);
    }

    #[test]
    fn merge_combines_counts_and_max() {
        let mut a = LatencyHistogram::new();
        let mut b = LatencyHistogram::new();
        a.record(100);
        b.record(5_000);
        a.merge(&b);
        assert_eq!(a.count(), 2);
        assert_eq!(a.max_ns(), 5_000);
    }
}
