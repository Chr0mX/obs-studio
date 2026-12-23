//! What the comparison tests share.
#![allow(dead_code)]

use std::ffi::{c_long, c_void};
use std::fmt::Debug;
use std::sync::{Mutex, PoisonError};

extern "C" {
    fn bnum_allocs() -> c_long;
    fn c_bnum_allocs() -> c_long;
    pub fn bfree(ptr: *mut c_void);
}

/// Runs a test and checks that it frees what the C and Rust versions allocate. The
/// counters are global, so only one such test runs at a time.
pub fn no_leaks(test: impl FnOnce()) {
    static ALONE: Mutex<()> = Mutex::new(());
    // SAFETY: neither function takes arguments.
    let live = || unsafe { bnum_allocs() + c_bnum_allocs() };
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let before = live();
    test();
    assert_eq!(live(), before, "allocations leaked");
}

pub fn same<T: PartialEq + Debug>(rust: T, c: T, input: &impl Debug) {
    assert_eq!(rust, c, "Rust (left) and C (right) differ for {input:02X?}");
}

/// Repeatable random numbers (xorshift64*).
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() >> 33) as usize % limit
    }

    pub fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    /// Up to `limit - 1` of these pieces in a row.
    pub fn sequence(&mut self, limit: usize, pieces: &[&str]) -> String {
        (0..self.below(limit)).map(|_| self.pick(pieces)).collect()
    }
}
