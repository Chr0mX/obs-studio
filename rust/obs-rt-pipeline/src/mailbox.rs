//! Lock-free "latest value wins" hand-off for reusable slots.
//!
//! A capture thread publishes far more often than it is worth queueing: the
//! compositor only ever wants the newest frame. The mailbox holds at most one
//! unread slot. Publishing over an unread slot recycles it immediately, so the
//! producer never blocks and no slot is ever allocated after construction.

use std::sync::Arc;

use crossbeam_queue::ArrayQueue;

/// Slots required for [`Producer::take_slot`] to always succeed: one being
/// written, one unread, and two held by the consumer while it swaps.
pub const MIN_SLOTS: usize = 4;

#[derive(Debug)]
struct Shared<T> {
    ready: ArrayQueue<T>,
    spare: ArrayQueue<T>,
}

/// Writing half. Not `Clone`: there is exactly one producer.
#[derive(Debug)]
pub struct Producer<T> {
    shared: Arc<Shared<T>>,
}

/// Reading half. Not `Clone`: there is exactly one consumer.
#[derive(Debug)]
pub struct Consumer<T> {
    shared: Arc<Shared<T>>,
}

/// Builds a mailbox around `slots`.
///
/// # Panics
/// If fewer than [`MIN_SLOTS`] slots are supplied.
pub fn mailbox<T>(slots: Vec<T>) -> (Producer<T>, Consumer<T>) {
    assert!(slots.len() >= MIN_SLOTS, "a mailbox needs at least {MIN_SLOTS} slots");
    let spare = ArrayQueue::new(slots.len());
    for slot in slots {
        // Capacity equals the slot count, so there is always room.
        let _ = spare.push(slot);
    }
    let shared = Arc::new(Shared {
        ready: ArrayQueue::new(1),
        spare,
    });
    (
        Producer {
            shared: Arc::clone(&shared),
        },
        Consumer { shared },
    )
}

impl<T> Producer<T> {
    /// Takes a slot to write into. `None` only if the caller already holds one
    /// or the consumer breaks its limit of two.
    pub fn take_slot(&mut self) -> Option<T> {
        self.shared.spare.pop()
    }

    /// Returns a slot without publishing it.
    pub fn give_back(&mut self, slot: T) {
        let _ = self.shared.spare.push(slot);
    }

    /// Makes `slot` the newest value. Returns `true` if it replaced one the
    /// consumer never read.
    pub fn publish(&mut self, slot: T) -> bool {
        match self.shared.ready.force_push(slot) {
            Some(unread) => {
                let _ = self.shared.spare.push(unread);
                true
            }
            None => false,
        }
    }
}

impl<T> Consumer<T> {
    /// Whether [`take_latest`](Self::take_latest) would currently return a slot.
    pub fn has_new(&self) -> bool {
        !self.shared.ready.is_empty()
    }

    /// Takes the newest unread slot. Pass it to [`recycle`](Self::recycle) once
    /// it has been superseded.
    pub fn take_latest(&mut self) -> Option<T> {
        self.shared.ready.pop()
    }

    /// Hands a slot back to the producer.
    pub fn recycle(&mut self, slot: T) {
        let _ = self.shared.spare.push(slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn newest_value_replaces_unread_one() {
        let (mut tx, mut rx) = mailbox(vec![0u32; 4]);
        for value in 1..=3 {
            let _ = tx.take_slot().unwrap();
            assert_eq!(tx.publish(value), value > 1);
        }
        assert!(rx.has_new());
        assert_eq!(rx.take_latest(), Some(3));
        assert!(!rx.has_new());
        assert_eq!(rx.take_latest(), None);
    }

    #[test]
    #[should_panic(expected = "at least 4 slots")]
    fn too_few_slots_are_rejected() {
        let _ = mailbox(vec![(); 3]);
    }

    /// Runs both halves flat out. The producer must never starve, values must
    /// only move forward, and every slot must survive.
    #[test]
    fn concurrent_use_never_starves_reorders_or_loses_slots() {
        const ROUNDS: u64 = if cfg!(debug_assertions) { 300_000 } else { 3_000_000 };
        let (mut tx, mut rx) = mailbox((0..4).map(|id| (id, 0u64)).collect::<Vec<(u8, u64)>>());

        let writer = thread::spawn(move || {
            for seq in 1..=ROUNDS {
                let (id, _) = tx.take_slot().expect("producer starved");
                tx.publish((id, seq));
            }
            tx
        });

        let mut held: Option<(u8, u64)> = None;
        while held.map_or(0, |(_, seq)| seq) < ROUNDS {
            if let Some(next) = rx.take_latest() {
                assert!(held.is_none_or(|(id, seq)| next.1 > seq && next.0 != id));
                if let Some(old) = held.replace(next) {
                    rx.recycle(old);
                }
            }
        }

        let mut tx = writer.join().unwrap();
        let mut ids: Vec<u8> = std::iter::from_fn(|| tx.take_slot()).map(|slot| slot.0).collect();
        ids.push(held.unwrap().0);
        ids.sort_unstable();
        assert_eq!(ids, [0, 1, 2, 3]);
    }
}
