//! A lock that the thread holding it can take again.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// Gives one thread at a time access to `T`. Because that thread can take the lock again,
/// it only gets a shared reference.
#[derive(Default)]
pub struct Reentrant<T> {
    lock: Mutex<()>,
    /// The thread that holds the lock, or 0
    owner: AtomicUsize,
    value: T,
}

// SAFETY: `with` lets only one thread at a time have a reference to the value.
unsafe impl<T: Send> Sync for Reentrant<T> {}

/// A number that no other running thread has, and that is not 0.
fn this_thread() -> usize {
    thread_local!(static MARKER: u8 = const { 0 });
    MARKER.with(|marker| std::ptr::from_ref(marker).addr())
}

impl<T> Reentrant<T> {
    pub fn with<R>(&self, access: impl FnOnce(&T) -> R) -> R {
        struct Release<'a>(&'a AtomicUsize);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.store(0, Ordering::Relaxed);
            }
        }

        let thread = this_thread();
        // Only this thread stores its own number, so the order of other accesses does not
        // matter.
        if self.owner.load(Ordering::Relaxed) == thread {
            return access(&self.value);
        }
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.owner.store(thread, Ordering::Relaxed);
        let _release = Release(&self.owner);
        access(&self.value)
    }
}
