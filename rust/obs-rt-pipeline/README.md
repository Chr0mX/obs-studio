# obs-rt-pipeline

Portable, `unsafe`-free building blocks for real-time video. The only dependency is
`crossbeam-queue`.

| Item | Purpose | Used by the plugin |
|---|---|---|
| `mailbox` | Lock-free "newest value wins" hand-off of reusable slots | yes |
| `CapturePolicy` | Bounds the capture rate by the output rate | yes |
| `LatencyHistogram` | Percentiles in fixed memory, at most 12.5% error | yes |
| `FramePool`, `FrameQueue` | Pre-allocated CPU frames and a bounded queue that evicts the oldest | no |
| `MonotonicClock`, `FramePacer`, `wait_until` | Drift-free deadlines from a rational frame rate | no |

The last two groups are for producers that generate frames or need them in system
memory. GPU capture needs neither: the desktop's own presents pace it.

```bash
cargo run --release --example pacing_sim -- 240 10 0   # fps, seconds, consumer work in µs
```

The example prints wake-up lateness and end-to-end latency for the CPU-buffer path.
The figures describe the machine's scheduler, not OBS.
