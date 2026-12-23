//! One capture engine per display: a capture thread that owns the duplication,
//! and the compositor-side view of the frames it publishes.
//!
//! Lock order: graphics context, then [`Engine::view`]. The capture thread takes
//! neither, so it can always be joined and can never stall the compositor.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use obs_rt_pipeline::{mailbox, CapturePolicy, Consumer, LatencyHistogram, Producer};
use obs_sys::*;

use crate::cursor::{CursorImage, PointerPosition};
use crate::draw::{self, FrameFormat};
use crate::log::{info, warning};
use crate::platform::{self, AdapterId, SharedTexture};

pub const SLOTS: usize = obs_rt_pipeline::mailbox::MIN_SLOTS;

/// A published frame. The pixels stay in GPU memory behind `handle`.
#[derive(Debug, Clone, Copy)]
pub struct FrameMeta {
    /// Shared handle of the texture holding the frame.
    pub handle: u32,
    /// Changes whenever the texture behind a slot is recreated. Handle values
    /// can be reused by the OS, so they cannot identify a texture on their own.
    pub generation: u64,
    pub format: FrameFormat,
    /// When the desktop presented the frame, on the `os_gettime_ns` clock.
    pub present_ns: u64,
}

#[derive(Debug)]
pub struct Slot {
    pub index: usize,
    pub frame: Option<FrameMeta>,
}

/// State both sides touch. Everything read per frame is atomic.
#[derive(Debug)]
struct Shared {
    stop: AtomicBool,
    /// False until the first frame, and again after a prolonged capture loss.
    live: AtomicBool,
    output_interval_ns: AtomicU64,
    pointer: PointerPosition,
    /// Bumped after `cursor` changes, so the compositor only locks it then.
    cursor_generation: AtomicU32,
    cursor: Mutex<Option<CursorImage>>,
}

/// The capture thread's side of an engine.
pub struct CaptureThread {
    pub monitor_id: String,
    /// The GPU libobs renders on; shared textures only work within one GPU.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub adapter: AdapterId,
    pub producer: Producer<Slot>,
    shared: Arc<Shared>,
    pub stats: CaptureStats,
}

#[derive(Default)]
pub struct CaptureStats {
    pub copied: u64,
    unread: u64,
    /// Wake-ups that carried only pointer movement and needed no copy.
    pub pointer_only: u64,
    /// Desktop presents folded into a later one before they were acquired.
    pub coalesced: u64,
    latency: LatencyHistogram,
}

impl CaptureThread {
    pub fn new(monitor_id: &str, adapter: AdapterId, output_interval_ns: u64) -> (Self, Consumer<Slot>) {
        let (producer, consumer) = mailbox((0..SLOTS).map(|index| Slot { index, frame: None }).collect());
        let capture = Self {
            monitor_id: monitor_id.to_owned(),
            adapter,
            producer,
            shared: Arc::new(Shared {
                stop: AtomicBool::new(false),
                live: AtomicBool::new(false),
                output_interval_ns: AtomicU64::new(output_interval_ns),
                pointer: PointerPosition::default(),
                cursor_generation: AtomicU32::new(0),
                cursor: Mutex::new(None),
            }),
            stats: CaptureStats::default(),
        };
        (capture, consumer)
    }

    /// A handle that makes the thread return when called.
    #[cfg(all(test, windows))]
    pub fn stopper(&self) -> impl Fn() + Send + 'static {
        let shared = Arc::clone(&self.shared);
        move || shared.stop.store(true, Release)
    }

    pub fn stopped(&self) -> bool {
        self.shared.stop.load(Acquire)
    }

    /// Rests for a short, precise interval between frames.
    pub fn rest(&self, copied: bool, acquired_ns: u64) {
        let policy = CapturePolicy::for_output_interval(self.shared.output_interval_ns.load(Relaxed));
        let rest_ns = policy.rest_ns(copied, acquired_ns, now_ns());
        if rest_ns > 0 {
            thread::sleep(Duration::from_nanos(rest_ns));
        }
    }

    /// Waits up to `duration`, returning early when asked to stop.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn pause(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while !self.stopped() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            thread::park_timeout(left);
        }
    }

    pub fn publish(&mut self, slot: Slot) {
        if let Some(frame) = &slot.frame {
            self.stats.latency.record(now_ns().saturating_sub(frame.present_ns));
        }
        self.stats.copied += 1;
        self.stats.unread += u64::from(self.producer.publish(slot));
        self.set_live(true);
    }

    pub fn set_live(&self, live: bool) {
        self.shared.live.store(live, Release);
    }

    pub fn set_pointer(&self, x: i32, y: i32, visible: bool) {
        self.shared.pointer.store(x, y, visible);
    }

    pub fn set_cursor(&self, image: CursorImage) {
        *lock(&self.shared.cursor) = Some(image);
        self.shared.cursor_generation.fetch_add(1, Release);
    }
}

/// The compositor's side: opened textures and the frame being shown.
struct View {
    consumer: Consumer<Slot>,
    current: Option<Slot>,
    /// Indexed by slot. A generation with no texture failed to open.
    textures: [Option<(u64, Option<SharedTexture>)>; SLOTS],
    cursor: *mut gs_texture_t,
    cursor_inverts: bool,
    cursor_generation: u32,
    shown: LatencyHistogram,
}

// SAFETY: the raw texture pointers are only dereferenced by libobs, and only
// while the graphics context is entered, which serialises access.
unsafe impl Send for View {}

impl View {
    /// Opens the slot's texture if needed and locks it for sampling.
    fn bind(&mut self, slot: &Slot) -> bool {
        let Some(frame) = &slot.frame else { return false };
        let entry = &mut self.textures[slot.index];
        if entry
            .as_ref()
            .is_none_or(|(generation, _)| *generation != frame.generation)
        {
            // Drop the stale texture before opening its replacement.
            *entry = None;
            *entry = Some((frame.generation, SharedTexture::open(frame)));
        }
        matches!(entry, Some((_, Some(texture))) if texture.lock())
    }

    fn texture(&self, slot: &Slot) -> Option<&SharedTexture> {
        self.textures[slot.index].as_ref()?.1.as_ref()
    }

    fn unlock(&self, slot: &Slot) {
        if let Some(texture) = self.texture(slot) {
            texture.unlock();
        }
    }

    /// Releases every GPU object. The graphics context must be entered.
    fn clear(&mut self) {
        if let Some(slot) = self.current.take() {
            self.unlock(&slot);
            self.consumer.recycle(slot);
        }
        self.textures = Default::default();
        // SAFETY: the caller has entered the graphics context; libobs accepts null.
        unsafe { gs_texture_destroy(self.cursor) };
        self.cursor = std::ptr::null_mut();
    }
}

pub struct Engine {
    monitor_id: String,
    shared: Arc<Shared>,
    view: Mutex<View>,
    /// Mirrors the current frame for callbacks that may run on any thread.
    size: AtomicU64,
    color_space: AtomicU32,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// Engines in use. Windows allows one duplication per display and process, so
/// sources showing the same display must share one.
static ENGINES: Mutex<Vec<Weak<Engine>>> = Mutex::new(Vec::new());
/// Threads told to stop but not joined yet, with the display each one held.
static RETIRED: Mutex<Vec<(String, JoinHandle<()>)>> = Mutex::new(Vec::new());
static UNLOADING: AtomicBool = AtomicBool::new(false);

impl Engine {
    /// Returns the engine for a display, starting it if necessary.
    pub fn acquire(monitor_id: &str) -> Option<Arc<Self>> {
        if UNLOADING.load(Acquire) {
            return None;
        }
        let adapter = {
            let _graphics = Graphics::enter();
            platform::graphics_adapter()?
        };
        let mut engines = lock(&ENGINES);
        engines.retain(|engine| engine.strong_count() > 0);
        if let Some(engine) = engines
            .iter()
            .filter_map(Weak::upgrade)
            .find(|e| e.monitor_id == monitor_id)
        {
            return Some(engine);
        }

        let (capture, consumer) = CaptureThread::new(monitor_id, adapter, output_interval_ns());
        let shared = Arc::clone(&capture.shared);
        let thread = thread::Builder::new()
            .name("rust-display-capture".into())
            .spawn(move || run(capture))
            .inspect_err(|error| warning!("could not start the capture thread: {error}"))
            .ok()?;

        let engine = Arc::new(Self {
            monitor_id: monitor_id.to_owned(),
            shared,
            view: Mutex::new(View {
                consumer,
                current: None,
                textures: Default::default(),
                cursor: std::ptr::null_mut(),
                cursor_inverts: false,
                cursor_generation: 0,
                shown: LatencyHistogram::new(),
            }),
            size: AtomicU64::new(0),
            color_space: AtomicU32::new(GS_CS_SRGB),
            thread: Mutex::new(Some(thread)),
        });
        engines.push(Arc::downgrade(&engine));
        Some(engine)
    }

    /// Adopts the newest frame and pointer shape. Called once per output frame;
    /// enters the graphics context only if there is something to adopt.
    pub fn poll(&self) {
        self.shared.output_interval_ns.store(output_interval_ns(), Relaxed);
        let cursor_generation = self.shared.cursor_generation.load(Acquire);
        {
            let view = lock(&self.view);
            if !view.consumer.has_new() && view.cursor_generation == cursor_generation {
                return;
            }
        }

        let _graphics = Graphics::enter();
        let mut view = lock(&self.view);
        if let Some(slot) = view.consumer.take_latest() {
            if view.bind(&slot) {
                if let Some(frame) = &slot.frame {
                    view.shown.record(now_ns().saturating_sub(frame.present_ns));
                    let (width, height) = frame.format.rotation.oriented(frame.format.width, frame.format.height);
                    self.size.store(u64::from(width) << 32 | u64::from(height), Relaxed);
                    self.color_space.store(frame.format.color_space, Relaxed);
                }
                if let Some(old) = view.current.replace(slot) {
                    view.unlock(&old);
                    view.consumer.recycle(old);
                }
            } else {
                view.consumer.recycle(slot);
            }
        }
        if view.cursor_generation != cursor_generation {
            view.cursor_generation = cursor_generation;
            if let Some(image) = lock(&self.shared.cursor).as_ref() {
                // SAFETY: the graphics context is entered.
                unsafe {
                    gs_texture_destroy(view.cursor);
                    view.cursor = draw::create_cursor_texture(image);
                }
                view.cursor_inverts = image.inverts;
            }
        }
    }

    /// Draws the current frame. Must be called from a `video_render` callback.
    pub fn render(&self, show_cursor: bool, force_sdr: bool) {
        if !self.shared.live.load(Acquire) {
            return;
        }
        let view = lock(&self.view);
        let Some(slot) = &view.current else { return };
        let (Some(texture), Some(frame)) = (view.texture(slot), &slot.frame) else {
            return;
        };
        // SAFETY: video_render runs with the graphics context entered, and
        // `current` is always a locked, open texture.
        unsafe {
            draw::draw_desktop(texture.raw(), &frame.format, force_sdr);
            if let (true, false, Some((x, y))) = (show_cursor, view.cursor.is_null(), self.shared.pointer.load()) {
                draw::draw_cursor(view.cursor, view.cursor_inverts, x, y);
            }
        }
    }

    /// Size on the canvas, or zero while nothing is being captured.
    pub fn size(&self) -> (u32, u32) {
        if !self.shared.live.load(Acquire) {
            return (0, 0);
        }
        let packed = self.size.load(Relaxed);
        ((packed >> 32) as u32, packed as u32)
    }

    pub fn color_space(&self) -> gs_color_space {
        self.color_space.load(Relaxed)
    }

    /// Asks the thread to stop. Returns it for joining, once.
    fn signal_stop(&self) -> Option<JoinHandle<()>> {
        self.shared.stop.store(true, Release);
        let handle = lock(&self.thread).take()?;
        handle.thread().unpark();
        Some(handle)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(handle) = self.signal_stop() {
            // The thread can take a full acquire timeout to notice. Joining here
            // would stall the compositor when a source is hidden.
            lock(&RETIRED).push((self.monitor_id.clone(), handle));
        }
        let _graphics = Graphics::enter();
        let view = self.view.get_mut().unwrap_or_else(PoisonError::into_inner);
        view.clear();
        info!("'{}' present to compositor: {}", self.monitor_id, summary(&view.shown));
    }
}

/// Stops and joins every capture thread. Sources that are still alive keep
/// working but show no new frames.
pub fn shut_down() {
    UNLOADING.store(true, Release);
    let running: Vec<_> = lock(&ENGINES).iter().filter_map(Weak::upgrade).collect();
    let mut handles: Vec<_> = running.iter().filter_map(|engine| engine.signal_stop()).collect();
    handles.extend(
        std::mem::take(&mut *lock(&RETIRED))
            .into_iter()
            .map(|(_, handle)| handle),
    );
    for handle in handles {
        let _ = handle.join();
    }
}

fn run(mut capture: CaptureThread) {
    // The display must be let go by its previous engine before it can be
    // duplicated again.
    let previous: Vec<_> = {
        let mut retired = lock(&RETIRED);
        let (same, other) = std::mem::take(&mut *retired)
            .into_iter()
            .partition(|(id, _)| *id == capture.monitor_id);
        *retired = other;
        same
    };
    for (_, handle) in previous {
        let _ = handle.join();
    }

    crate::log::guard("the capture thread", (), || platform::run(&mut capture));
    capture.set_live(false);

    let stats = &capture.stats;
    info!(
        "'{}' stopped: {} frames copied ({} superseded before use), {} pointer-only wake-ups, {} presents coalesced",
        capture.monitor_id, stats.copied, stats.unread, stats.pointer_only, stats.coalesced
    );
    info!(
        "'{}' present to published: {}",
        capture.monitor_id,
        summary(&stats.latency)
    );
}

fn summary(histogram: &LatencyHistogram) -> String {
    let ms = |p| histogram.percentile(p).unwrap_or(0) as f64 / 1e6;
    format!(
        "{} samples, p50 {:.2} ms, p99 {:.2} ms, p99.9 {:.2} ms, max {:.2} ms",
        histogram.count(),
        ms(50.0),
        ms(99.0),
        ms(99.9),
        histogram.max_ns() as f64 / 1e6
    )
}

/// The clock libobs stamps frames with. Monotonic; QPC on Windows.
pub fn now_ns() -> u64 {
    // SAFETY: no preconditions.
    unsafe { os_gettime_ns() }
}

fn output_interval_ns() -> u64 {
    // SAFETY: only reads libobs state, which exists while the module is loaded.
    unsafe { obs_get_frame_interval_ns() }
}

/// Locks a mutex, ignoring poisoning: panics are contained by the FFI guard and
/// no critical section here leaves its data half-updated.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Holds the graphics context. Re-entrant on one thread.
pub struct Graphics(());

impl Graphics {
    pub fn enter() -> Self {
        // SAFETY: balanced by the leave in `drop`.
        unsafe { obs_enter_graphics() };
        Self(())
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        // SAFETY: entered in `enter`.
        unsafe { obs_leave_graphics() };
    }
}
