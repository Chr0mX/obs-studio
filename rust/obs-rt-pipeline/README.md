# obs-rt-pipeline

Pure-Rust core for a high-framerate capture → encode pipeline. It holds the
pieces that must be right before any OBS or GPU binding is added: pre-allocated
frame buffers, a bounded lock-free hand-off, a single monotonic timeline, drift-free
pacing and fixed-memory latency statistics. It contains no `unsafe` code and no
libobs FFI.

## Status

| Part | State |
|---|---|
| `FramePool`, `PooledFrame` (pre-allocated buffers, return on drop) | Implemented, unit-tested |
| `FrameQueue` (bounded, drop-oldest on the producer side) | Implemented, unit-tested |
| `MonotonicClock`, `FramePacer` (exact rational rate), `wait_until` | Implemented, unit-tested |
| `LatencyHistogram` (log-linear, 512 buckets, ≤12.5% error) | Implemented, unit-tested |
| libobs FFI (`obs_source_frame`, video output callbacks) | **Not started.** Needs the scope decision below. |
| GPU textures (D3D11/12, Vulkan, DMA-BUF, IOSurface) | **Not started.** Pool currently holds CPU buffers only. |
| Encoder hand-off (NVENC, QuickSync, AMF, VideoToolbox) | **Not started.** |

Built and tested in a Linux container: `cargo test` passes 19 of 19 tests and
`cargo clippy --all-targets -D warnings` is clean. Nothing here has run inside
OBS or on Windows yet.

## Thread model

```
capture thread (producer)                     render / encode thread (consumer)
 ─────────────────────────                     ──────────────────────────────────
 FramePacer.next_deadline()                    FrameQueue.pop()
 wait_until(deadline)        (sleep + 200µs spin)   │
 FramePool.acquire()  ─── None → drop, count       │ read frame.pts_ns, pixels
 stamp pts_ns = deadline                          │ encode / composite
 FrameQueue.push_latest() ── evicts oldest ───────▶ drop(PooledFrame) → back to pool
```

No mutex is on the frame path. The producer never blocks on the consumer: when
the consumer is slow, the oldest queued frame is evicted (`PushOutcome::EvictedOldest`)
and the count is exposed through `FrameQueue::evicted_count()`.

## Buffer lifecycle

1. `FramePool::new` allocates `N` frames of identical size once.
2. `acquire()` pops a buffer from a bounded lock-free free list. No allocation.
3. The producer writes pixels and sets `pts_ns` and `sequence`.
4. The buffer moves through the `FrameQueue` by value (a pointer move, not a copy).
5. Dropping the `PooledFrame` pushes the buffer back to the free list.

Pool size must be at least `queue capacity + frames held by producer + frames held by consumer + 1`,
or `acquire()` returns `None` under load.

## Timing

All PTS values come from one `MonotonicClock` (`std::time::Instant`). Video PTS
is the pacing deadline, not the moment the producer happened to wake, so
scheduling jitter does not appear as video timing error. Audio must use the same
clock. `FramePacer` computes `origin + n·den/num` in `u128` on each frame, so 240 fps and
59.94 fps (`60000/1001`) do not accumulate rounding error.

## Build and run

```bash
cd rust/obs-rt-pipeline
cargo test
cargo clippy --all-targets -- -D warnings
cargo run --release --example pacing_sim -- 240 10 0      # fps seconds consumer_work_us
cargo run --release --example pacing_sim -- 120 10 2000
```

Toolchain: stable Rust 1.75 or newer (edition 2021). The only dependency is `crossbeam-queue` 0.3.

### Sample output (Linux container, not a target machine)

```
target: 240 fps for 5 s, consumer work 0 µs/frame
produced: 1201  consumed: 1201  evicted: 0
dropped (no free buffer): 0  missed slots (stalls): 0
wake lateness  p50 0.3 µs  p99 131.1 µs  p99.9 1310.7 µs  max 1996.6 µs
end-to-end     p50 61.4 µs  p99 180.2 µs  p99.9 1310.7 µs  max 2086.7 µs
```

These numbers describe this container's scheduler, not Windows or your hardware.
Use them only to confirm that the harness works. Compare them with the same
command on the target machine.

## Measuring against the C/C++ path

1. **Frame-time variance.** Record `wake lateness` (actual wake minus deadline) and the
   presentation interval per frame. Report p50, p99 and p99.9. Mean FPS hides
   the stalls that show up as dropped frames.
2. **End-to-end latency.** Record `now − pts_ns` at the consumer, as the example does.
   Run the same measurement on the original OBS path, using the same frame
   stamping, so the numbers are comparable.
3. **CPU overhead.** Run the target 60 s and read process CPU time (`perf stat -e task-clock`,
   or Windows Performance Recorder / Process Explorer). Compare per-frame CPU time,
   not total CPU, because the two runs may not produce the same frame count.
4. **Hot spots.** `perf record -g` on Linux, or Tracy with the `tracing` crate
   spans on `acquire`, `push_latest`, `wait_until` and the encoder call.
   Watch for any `malloc` in the per-frame loop (`perf report -g caller --symbol-filter=malloc`).
5. **Copies.** Count `memcpy` bytes per frame. The target is zero copies between
   capture and encoder once GPU textures replace the CPU buffers.

## Known limits

- `wait_until` depends on OS sleep granularity. Windows defaults to about 15.6 ms
  unless the process raises timer resolution. Without that, pacing at 120–240 fps
  will show large wake lateness. The FFI layer must call `timeBeginPeriod(1)` or use a
  high-resolution waitable timer before this is valid.
- The pool holds CPU `Vec<u8>` buffers. It is not yet a GPU texture pool. Each frame
  is still a CPU-to-GPU upload until the GPU path is added.
- `FrameQueue` supports a single producer. Several consumers are safe, but the
  eviction logic assumes only one thread calls `push_latest`.
- Thread priority and CPU pinning are not set here. `std` has no API for them.
  They belong in the platform layer, using `SetThreadPriority` with MMCSS on Windows.
