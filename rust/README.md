# Rust components for OBS Studio

| Crate | Contents |
|---|---|
| `libobs-rs` | Parts of libobs itself, linked into it by CMake |
| `obs-rust-capture` | The plugin: a "Display Capture (Rust)" source for Windows |
| `obs-sys` | libobs bindings, generated from this repository's headers |
| `obs-rt-pipeline` | Portable building blocks without `unsafe` or OBS dependencies |

[PORTING.md](PORTING.md) tracks the rewrite of OBS as a whole. The rest of this page is
about the plugin. It registers a separate source type,
`rust_monitor_capture`, next to the built-in `monitor_capture`.

## Design

`plugins/win-capture` polls desktop duplication once per output frame, on OBS's
graphics thread and with the graphics context held. This plugin moves that work to
a thread per display, with its own Direct3D 11 device:

```
capture thread (one per display)             OBS graphics thread
AcquireNextFrame   blocks until a present
CopyResource       GPU to GPU
publish     ──────── mailbox ────────▶       video_tick: adopt the newest frame
rest               3/4 of an output frame    video_render: sample the texture
```

| | `monitor_capture` (DXGI) | `rust_monitor_capture` |
|---|---|---|
| Acquire and copy | graphics thread, context held | capture thread, own device |
| Tick without a new frame | enters the graphics context, polls DXGI | a few atomic loads and uncontended locks |
| Pointer-only update | copies the whole desktop | no copy |
| After a display mode change | retries after 3 s | retries after 10 ms, backing off to 1 s |
| Pointer image | `GetCursorInfo` every tick | supplied by the duplication when it changes |

- **Buffers.** Four shared textures per display, created on the first frame and
  again only if the size or format changes. One is being written, one is unread and
  up to two are held by the compositor while it swaps, so the capture thread always
  finds a free one. Pixels never enter system memory.
- **Synchronisation.** The mailbox hands over ownership of a texture without locks.
  A keyed mutex on each texture orders the GPU work.
- **Copy rate.** The rest after each copy bounds the cost when the display is
  faster than the canvas.
- **Timing.** Frames carry the time the desktop presented them, on the clock
  `os_gettime_ns` uses. libobs composites synchronous sources at its own frame
  times, so this value is used for measurement and does not affect A/V sync.
- **Several sources** showing the same display share one capture.

### Limits

- Desktop duplication only. There is no Windows Graphics Capture fallback, so a
  display attached to a GPU other than the one OBS renders on cannot be captured.
- Windows allows one duplication per display and process. The built-in source with
  the DXGI method and this one cannot capture the same display at the same time.
- A pointer that both inverts the desktop and uses colours other than black and
  white is drawn with its inverting pixels solid.

## Build and install (Windows)

Needs Rust 1.85 or newer with the MSVC toolchain. Neither OBS sources nor `obs.lib`
are needed.

libobs refuses plugins that claim a newer API than its own, and this tree declares
33.0. Set `OBS_API` to the version of the OBS you will load the plugin into:

```powershell
cd rust
$env:OBS_API = "32.0"
cargo build --release -p obs-rust-capture
```

With OBS closed, from the same directory, in an elevated PowerShell:

```powershell
$obs = "C:\Program Files\obs-studio"
$data = "$obs\data\obs-plugins\obs_rust_capture"
New-Item -ItemType Directory -Force $data | Out-Null
Copy-Item target\release\obs_rust_capture.dll "$obs\obs-plugins\64bit"
Copy-Item -Recurse -Force obs-rust-capture\data\* $data
```

The DLL and the data directory must keep the same name, or the labels fall back to
their translation keys.

GitHub Actions (`.github/workflows/rust.yaml`) builds the same files with MSVC on every
push to `Rust-Rewrite` that changes `rust/`. Each run has a zip with the plugin, a
live capture test and install steps, built for OBS 30.0 and newer.

## Test

```bash
cargo test
```

On Windows the test programs load `obs.dll`, so OBS's `bin\64bit` must be on `PATH`.
This test captures the live desktop for three seconds without starting OBS. It
reads each frame back through a second device, as libobs would:

```powershell
$env:PATH = "C:\Program Files\obs-studio\bin\64bit;$env:PATH"
cargo test -p obs-rust-capture -- --ignored --nocapture
```

`obs-rust-capture/tests/libobs/run.sh <OBS build directory>` runs the plugin inside a
real libobs on Linux with generated frames and checks the composited pixels. It
needs a build with libobs and libobs-opengl, plus Xvfb.

## Measure

When a capture stops, the plugin logs its frame counts and two latency
distributions (p50, p99, p99.9, max) to the OBS log:

- *present to published*: the capture thread's share;
- *present to compositor*: how old the desktop image is when OBS adopts it.

To compare with the built-in source, use the same scene, display and canvas frame
rate, set the built-in source's method to DXGI, and let each run for a few minutes:

1. **Graphics thread time.** OBS logs its profiler results on exit. Compare
   `tick_sources` and `obs_graphics_thread` at the median and 99th percentile.
2. **Missed frames.** Compare "Frames missed due to rendering lag" in the Stats dock.
3. **CPU per thread.** In System Informer, compare the cycles of the graphics thread
   and `rust-display-capture`. Look at the sum: moving work is not saving it.
4. **GPU.** Compare the copy and 3D engines in Task Manager, once with a static
   desktop and a moving mouse, and once with a game running.
