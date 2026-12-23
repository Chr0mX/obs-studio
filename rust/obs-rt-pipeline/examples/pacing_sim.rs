//! Synthetic capture → consumer run that measures pacing jitter and end-to-end
//! latency with the crate's own primitives. No OBS, no GPU, no encoder.
//!
//! Usage:
//!   cargo run --release --example pacing_sim -- [fps] [seconds] [consumer_work_us]
//! Defaults: 240 fps, 10 seconds, 0 µs of consumer work.

use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use obs_rt_pipeline::{
    wait_until, FramePacer, FramePool, FrameQueue, LatencyHistogram, MonotonicClock, PixelFormat, PushOutcome,
};

fn arg_or<T: std::str::FromStr>(idx: usize, default: T) -> T {
    env::args().nth(idx).and_then(|s| s.parse().ok()).unwrap_or(default)
}

fn fmt_us(ns: Option<u64>) -> String {
    match ns {
        Some(v) => format!("{:.1} µs", v as f64 / 1_000.0),
        None => "n/a".to_string(),
    }
}

fn main() {
    let fps: u64 = arg_or(1, 240);
    let seconds: u64 = arg_or(2, 10);
    let work_us: u64 = arg_or(3, 0);

    // 1920x1080 NV12 is 3,110,400 bytes per frame. Pool size is fixed at start-up.
    let pool = FramePool::new(PixelFormat::Nv12, 1920, 1080, 6).expect("pool");
    let queue = Arc::new(FrameQueue::new(2));
    let done = Arc::new(AtomicBool::new(false));
    let clock = MonotonicClock::new();

    // Producer: paces to exact deadlines, stamps PTS from the deadline, drops on
    // pool exhaustion instead of allocating.
    let producer = {
        let queue = Arc::clone(&queue);
        let done = Arc::clone(&done);
        thread::spawn(move || {
            let mut wake_lateness = LatencyHistogram::new();
            let mut pacer = FramePacer::new(fps, 1, clock.now_ns()).expect("pacer");
            let end_ns = clock.now_ns() + seconds * 1_000_000_000;
            let mut produced = 0u64;
            let mut no_buffer = 0u64;
            let mut missed_slots = 0u64;

            while clock.now_ns() < end_ns {
                let deadline = pacer.next_deadline();
                wait_until(&clock, deadline);
                let woke = clock.now_ns();
                wake_lateness.record(woke.saturating_sub(deadline));

                let period_ns = 1_000_000_000 / fps;
                if woke > deadline + period_ns {
                    // Stalled for more than a whole period: skip the slots we missed
                    // rather than emitting a burst of back-to-back frames.
                    missed_slots += pacer.skip_past(woke);
                }

                match pool.acquire() {
                    Some(mut frame) => {
                        frame.sequence = produced;
                        frame.pts_ns = deadline;
                        produced += 1;
                        if queue.push_latest(frame) == PushOutcome::EvictedOldest {
                            // Consumer fell behind; the stale frame was dropped.
                        }
                    }
                    None => no_buffer += 1,
                }
            }
            done.store(true, Ordering::Release);
            (produced, no_buffer, missed_slots, wake_lateness)
        })
    };

    // Consumer: measures end-to-end latency (now - PTS) for every frame it takes.
    // Sleeps briefly when empty to keep CPU low; that sleep is part of the measured latency.
    let consumer = {
        let queue = Arc::clone(&queue);
        let done = Arc::clone(&done);
        thread::spawn(move || {
            let mut latency = LatencyHistogram::new();
            let mut consumed = 0u64;
            loop {
                match queue.pop() {
                    Some(frame) => {
                        let now = clock.now_ns();
                        latency.record(now.saturating_sub(frame.pts_ns));
                        consumed += 1;
                        if work_us > 0 {
                            thread::sleep(Duration::from_micros(work_us));
                        }
                        drop(frame); // buffer returns to the pool
                    }
                    None => {
                        if done.load(Ordering::Acquire) && queue.is_empty() {
                            break;
                        }
                        thread::sleep(Duration::from_micros(50));
                    }
                }
            }
            (consumed, latency)
        })
    };

    let (produced, no_buffer, missed, wake) = producer.join().expect("producer panicked");
    let (consumed, latency) = consumer.join().expect("consumer panicked");

    println!("target: {fps} fps for {seconds} s, consumer work {work_us} µs/frame");
    println!(
        "produced: {produced}  consumed: {consumed}  evicted: {}",
        queue.evicted_count()
    );
    println!("dropped (no free buffer): {no_buffer}  missed slots (stalls): {missed}");
    println!(
        "wake lateness  p50 {}  p99 {}  p99.9 {}  max {}",
        fmt_us(wake.percentile(50.0)),
        fmt_us(wake.percentile(99.0)),
        fmt_us(wake.percentile(99.9)),
        fmt_us(Some(wake.max_ns()))
    );
    println!(
        "end-to-end     p50 {}  p99 {}  p99.9 {}  max {}",
        fmt_us(latency.percentile(50.0)),
        fmt_us(latency.percentile(99.0)),
        fmt_us(latency.percentile(99.9)),
        fmt_us(Some(latency.max_ns()))
    );
}
