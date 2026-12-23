//! The capture thread.
//!
//! It blocks in `AcquireNextFrame` until the desktop presents, copies the frame
//! into a shared texture on the GPU, publishes it and rests. Pixels never reach
//! system memory, and pointer-only updates are not copied at all.

use std::fmt;
use std::time::{Duration, Instant};

use windows::core::{w, Interface, HRESULT};
use windows::Win32::Foundation::{HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Performance::QueryPerformanceFrequency;
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW};

use super::shared::SlotTexture;
use super::{find_monitor, sdr_white_nits, AdapterId};
use crate::cursor::{decode_shape, ShapeKind};
use crate::draw::{FrameFormat, Rotation};
use crate::engine::{now_ns, CaptureThread, FrameMeta, SLOTS};
use crate::log::{info, warning};

/// Upper bound on how long a stop request goes unnoticed on an idle desktop.
const ACQUIRE_TIMEOUT_MS: u32 = 100;
/// The last frame stays on screen this long after a loss, which hides the gap a
/// mode switch causes. After that the source goes blank rather than stale.
const BLANK_AFTER: Duration = Duration::from_millis(500);
const RETRY_MIN: Duration = Duration::from_millis(10);
const RETRY_MAX: Duration = Duration::from_millis(1000);
/// The highest relative priority. A game saturating the GPU would otherwise
/// delay the copy, which has to finish before the frame can be composited.
const GPU_THREAD_PRIORITY: i32 = 7;
/// Larger than any shape Windows produces (256x256 BGRA).
const MAX_SHAPE_BYTES: u32 = 4 << 20;

/// A failed step and why it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fault {
    step: &'static str,
    code: HRESULT,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:#010X} {})", self.step, self.code.0, self.code.message())
    }
}

trait Step<T> {
    fn step(self, step: &'static str) -> Result<T, Fault>;
}

impl<T> Step<T> for windows::core::Result<T> {
    fn step(self, step: &'static str) -> Result<T, Fault> {
        self.map_err(|error| Fault {
            step,
            code: error.code(),
        })
    }
}

pub fn run(capture: &mut CaptureThread) {
    let _priority = MultimediaPriority::enter();
    let mut gpu: Option<Gpu> = None;
    let mut retry = RETRY_MIN;
    let mut lost_at = Instant::now();
    let mut reported: Option<Fault> = None;

    while !capture.stopped() {
        let fault = match Session::open(&mut gpu, capture) {
            Ok(mut session) => {
                info!("'{}' capturing {}", capture.monitor_id, session.describe());
                reported = None;
                let result = session.capture(capture);
                if session.frames > 0 {
                    retry = RETRY_MIN;
                    lost_at = Instant::now();
                }
                match result {
                    Ok(()) => return,
                    Err(fault) => fault,
                }
            }
            Err(fault) => fault,
        };

        // A display that stays unavailable fails the same way on every retry.
        if reported.as_ref() != Some(&fault) {
            warning!("'{}' {fault}; retrying", capture.monitor_id);
            reported = Some(fault);
        }
        if lost_at.elapsed() >= BLANK_AFTER {
            capture.set_live(false);
        }
        capture.pause(retry);
        retry = (retry * 2).min(RETRY_MAX);
    }
}

/// Raises the thread through the multimedia scheduler, as audio and capture
/// applications do, without needing elevated rights.
struct MultimediaPriority(Option<HANDLE>);

impl MultimediaPriority {
    fn enter() -> Self {
        let mut index = 0;
        // SAFETY: a literal task name and a valid output.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Capture"), &mut index) };
        Self(
            handle
                .inspect_err(|error| warning!("multimedia priority unavailable: {error}"))
                .ok(),
        )
    }
}

impl Drop for MultimediaPriority {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // SAFETY: the handle belongs to this thread and is reverted once.
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

/// The capture thread's own device. Keeping it apart from libobs's device means
/// copies never contend for the compositor's context.
struct Gpu {
    factory: IDXGIFactory4,
    adapter: IDXGIAdapter,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    textures: [Option<SlotTexture>; SLOTS],
}

impl Gpu {
    fn create(adapter_id: AdapterId) -> Result<Self, Fault> {
        // SAFETY: standard device creation; every output is checked before use.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().step("could not create a DXGI factory")?;
            let adapter: IDXGIAdapter = factory
                .EnumAdapterByLuid(adapter_id)
                .step("could not find the GPU OBS renders on")?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .step("could not create a Direct3D device")?;
            let missing = Fault {
                step: "Direct3D returned no device",
                code: DXGI_ERROR_NOT_FOUND,
            };
            let (Some(device), Some(context)) = (device, context) else {
                return Err(missing);
            };
            if let Ok(dxgi) = device.cast::<IDXGIDevice>() {
                // Best effort: refused without the matching process priority.
                let _ = dxgi.SetGPUThreadPriority(GPU_THREAD_PRIORITY);
            }
            Ok(Self {
                factory,
                adapter,
                device,
                context,
                textures: Default::default(),
            })
        }
    }

    /// False once the GPU was reset or the display topology changed. The factory
    /// then reports outdated outputs and HDR state.
    fn is_current(&self) -> bool {
        // SAFETY: plain queries on live objects.
        unsafe { self.device.GetDeviceRemovedReason().is_ok() && self.factory.IsCurrent().as_bool() }
    }
}

/// One uninterrupted duplication of a display.
struct Session<'a> {
    gpu: &'a mut Gpu,
    duplication: IDXGIOutputDuplication,
    rotation: Rotation,
    hdr: bool,
    sdr_white_nits: f32,
    qpc_frequency: i64,
    holding_frame: bool,
    shape: Vec<u8>,
    frames: u64,
    size: (u32, u32),
}

impl<'a> Session<'a> {
    fn open(slot: &'a mut Option<Gpu>, capture: &CaptureThread) -> Result<Self, Fault> {
        let not_found = |step| Fault {
            step,
            code: DXGI_ERROR_NOT_FOUND,
        };
        // The handle changes when displays are reconfigured, so look it up anew.
        let monitor = find_monitor(&capture.monitor_id).ok_or(not_found("the display is not connected"))?;

        if !slot.as_ref().is_some_and(Gpu::is_current) {
            *slot = None;
            *slot = Some(Gpu::create(capture.adapter)?);
        }
        let Some(gpu) = slot.as_mut() else {
            return Err(not_found("Direct3D returned no device"));
        };

        // SAFETY: COM calls on live objects with valid arguments.
        unsafe {
            let (output, desc) = (0..)
                .map_while(|index| gpu.adapter.EnumOutputs(index).ok())
                .filter_map(|output| {
                    let output: IDXGIOutput6 = output.cast().ok()?;
                    let desc = output.GetDesc1().ok()?;
                    Some((output, desc))
                })
                .find(|(_, desc)| desc.Monitor == monitor)
                .ok_or(not_found("the display is not attached to the GPU OBS renders on"))?;

            let formats = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
            let duplication = output
                .DuplicateOutput1(&gpu.device, 0, &formats)
                .step("could not duplicate the display")?;

            let mut qpc_frequency = 0;
            QueryPerformanceFrequency(&mut qpc_frequency).step("no performance counter")?;

            let mode = duplication.GetDesc().ModeDesc;
            Ok(Self {
                gpu,
                duplication,
                rotation: match desc.Rotation {
                    DXGI_MODE_ROTATION_ROTATE90 => Rotation::R90,
                    DXGI_MODE_ROTATION_ROTATE180 => Rotation::R180,
                    DXGI_MODE_ROTATION_ROTATE270 => Rotation::R270,
                    _ => Rotation::None,
                },
                hdr: desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                sdr_white_nits: sdr_white_nits(monitor),
                qpc_frequency: qpc_frequency.max(1),
                holding_frame: false,
                shape: Vec::new(),
                frames: 0,
                size: (mode.Width, mode.Height),
            })
        }
    }

    fn describe(&self) -> String {
        let (width, height) = self.size;
        format!(
            "{width}x{height}, rotation {:?}, {}, SDR white {} nits",
            self.rotation,
            if self.hdr { "HDR" } else { "SDR" },
            self.sdr_white_nits
        )
    }

    /// Captures until asked to stop (`Ok`) or the duplication is lost (`Err`).
    fn capture(&mut self, capture: &mut CaptureThread) -> Result<(), Fault> {
        while !capture.stopped() {
            // Held across the rest on purpose: while a client owns the frame,
            // Windows accumulates changes instead of copying each present.
            self.release_frame()?;

            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            // SAFETY: both outputs are valid; the previous frame was released.
            match unsafe {
                self.duplication
                    .AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut info, &mut resource)
            } {
                Ok(()) => self.holding_frame = true,
                Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(error) => return Err(error).step("the capture was interrupted"),
            }
            let acquired_ns = now_ns();

            self.update_pointer(&info, capture);
            // A zero present time means only the pointer changed. The first
            // acquisition carries the full desktop even if nothing presented.
            let copy = info.LastPresentTime != 0 || self.frames == 0;
            if copy {
                let resource: IDXGIResource = resource.ok_or(Fault {
                    step: "the frame has no image",
                    code: DXGI_ERROR_NOT_FOUND,
                })?;
                self.copy_frame(&resource, &info, acquired_ns, capture)?;
                capture.stats.coalesced += u64::from(info.AccumulatedFrames.saturating_sub(1));
            } else {
                capture.stats.pointer_only += 1;
            }
            capture.rest(copy, acquired_ns);
        }
        Ok(())
    }

    fn release_frame(&mut self) -> Result<(), Fault> {
        if !std::mem::take(&mut self.holding_frame) {
            return Ok(());
        }
        // SAFETY: a frame is held.
        unsafe { self.duplication.ReleaseFrame() }.step("the capture was interrupted")
    }

    fn copy_frame(
        &mut self,
        resource: &IDXGIResource,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        acquired_ns: u64,
        capture: &mut CaptureThread,
    ) -> Result<(), Fault> {
        let frame: ID3D11Texture2D = resource.cast().step("the frame is not a texture")?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid output.
        unsafe { frame.GetDesc(&mut desc) };

        // The mailbox has enough slots for this to always succeed.
        let Some(mut slot) = capture.producer.take_slot() else {
            return Ok(());
        };
        let texture = &mut self.gpu.textures[slot.index];
        if !texture.as_ref().is_some_and(|texture| texture.fits(&desc)) {
            *texture = None;
        }
        let copied = match texture {
            Some(texture) => Ok(texture),
            None => SlotTexture::create(&self.gpu.device, &desc).map(|created| texture.insert(created)),
        }
        .step("could not create a shared texture")
        .and_then(|texture| {
            texture
                .copy_from(&self.gpu.context, &frame)
                .step("could not copy the frame")?;
            Ok((texture.handle, texture.generation))
        });
        let (handle, generation) = match copied {
            Ok(ids) => ids,
            Err(fault) => {
                // Start over with a fresh texture; this one's lock state is suspect.
                self.gpu.textures[slot.index] = None;
                capture.producer.give_back(slot);
                return Err(fault);
            }
        };

        slot.frame = Some(FrameMeta {
            handle,
            generation,
            format: FrameFormat {
                width: desc.Width,
                height: desc.Height,
                rotation: self.rotation,
                color_space: if self.hdr {
                    obs_sys::GS_CS_709_SCRGB
                } else if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                    obs_sys::GS_CS_SRGB_16F
                } else {
                    obs_sys::GS_CS_SRGB
                },
                sdr_white_nits: self.sdr_white_nits,
            },
            // The first frame shows a desktop that may have been still for minutes.
            present_ns: match info.LastPresentTime {
                ticks if ticks != 0 && self.frames > 0 => ticks_to_ns(ticks, self.qpc_frequency),
                _ => acquired_ns,
            },
        });
        capture.publish(slot);
        self.frames += 1;
        Ok(())
    }

    /// Publishes pointer changes. Failing to read a shape only costs the pointer
    /// image, so it never interrupts the capture.
    fn update_pointer(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, capture: &CaptureThread) {
        if info.LastMouseUpdateTime != 0 {
            let position = info.PointerPosition;
            capture.set_pointer(position.Position.x, position.Position.y, position.Visible.as_bool());
        }

        let size = info.PointerShapeBufferSize;
        if size == 0 || size > MAX_SHAPE_BYTES {
            return;
        }
        self.shape.resize(size as usize, 0);
        let mut required = 0;
        let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        // SAFETY: the buffer holds `size` bytes and a frame is held.
        let read = unsafe {
            self.duplication
                .GetFramePointerShape(size, self.shape.as_mut_ptr().cast(), &mut required, &mut shape)
        };
        if read.is_err() {
            return;
        }
        let kind = match DXGI_OUTDUPL_POINTER_SHAPE_TYPE(shape.Type as i32) {
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME => ShapeKind::Monochrome,
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR => ShapeKind::Color,
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR => ShapeKind::MaskedColor,
            _ => return,
        };
        if let Some(image) = decode_shape(kind, shape.Width, shape.Height, shape.Pitch, &self.shape) {
            capture.set_cursor(image);
        }
    }
}

/// Converts QPC ticks to the nanosecond clock `os_gettime_ns` uses.
fn ticks_to_ns(ticks: i64, frequency: i64) -> u64 {
    (u128::from(ticks.max(0) as u64) * 1_000_000_000 / u128::from(frequency.max(1) as u64)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second device on the same GPU, standing in for libobs's.
    struct Reader {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
    }

    impl Reader {
        /// Reads the centre pixel of a published frame through its shared handle.
        fn center_pixel(&self, frame: &FrameMeta) -> Vec<u8> {
            // SAFETY: plain Direct3D calls with valid arguments; the staging
            // texture is mapped for reading and stays mapped while it is read.
            unsafe {
                let mut shared: Option<ID3D11Texture2D> = None;
                self.device
                    .OpenSharedResource(HANDLE(frame.handle as usize as _), &mut shared)
                    .unwrap();
                let shared = shared.unwrap();
                let mutex: IDXGIKeyedMutex = shared.cast().unwrap();
                assert_eq!(
                    (mutex.vtable().AcquireSync)(mutex.as_raw(), 0, 100),
                    HRESULT(0),
                    "slot still locked"
                );
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                shared.GetDesc(&mut desc);
                assert_eq!((desc.Width, desc.Height), (frame.format.width, frame.format.height));
                let staging = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    MiscFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..desc
                };
                let mut copy = None;
                self.device.CreateTexture2D(&staging, None, Some(&mut copy)).unwrap();
                let copy = copy.unwrap();
                self.context.CopyResource(&copy, &shared);
                mutex.ReleaseSync(0).unwrap();
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .unwrap();
                let bytes = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                    8
                } else {
                    4
                };
                let offset = (desc.Height / 2 * mapped.RowPitch) as usize + desc.Width as usize / 2 * bytes;
                let pixel = std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(offset), bytes).to_vec();
                self.context.Unmap(&copy, 0);
                pixel
            }
        }
    }

    /// Captures the live primary display for three seconds, without OBS running.
    /// Needs a desktop session, and obs.dll with its dependencies on PATH.
    #[test]
    #[ignore = "captures the real desktop"]
    fn captures_the_live_desktop() {
        use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        // DuplicateOutput1 needs this. In OBS, Qt sets it up.
        // SAFETY: no windows exist yet.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

        let monitor = super::super::list_monitors()
            .into_iter()
            .find(|m| m.primary)
            .expect("no primary display");
        let handle = find_monitor(&monitor.id).unwrap();
        // SAFETY: enumeration calls on live objects.
        let adapter_id = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            (0..)
                .map_while(|i| factory.EnumAdapters(i).ok())
                .find(|adapter| {
                    (0..)
                        .map_while(|i| adapter.EnumOutputs(i).ok())
                        .any(|output| output.GetDesc().is_ok_and(|desc| desc.Monitor == handle))
                })
                .expect("no GPU drives the primary display")
                .GetDesc()
                .unwrap()
                .AdapterLuid
        };
        let gpu = Gpu::create(adapter_id).unwrap();
        let reader = Reader {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
        };

        let (mut capture, mut consumer) = CaptureThread::new(&monitor.id, adapter_id, 1_000_000_000 / 240);
        let stop = capture.stopper();
        let thread = std::thread::spawn(move || {
            run(&mut capture);
            (
                capture.stats.copied,
                capture.stats.pointer_only,
                capture.stats.coalesced,
            )
        });

        let started = Instant::now();
        let (mut frames, mut last_present, mut last) = (0u32, 0u64, None);
        while started.elapsed() < Duration::from_secs(3) {
            let Some(slot) = consumer.take_latest() else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            let frame = slot.frame.unwrap();
            assert!(frame.present_ns >= last_present, "frames went backwards");
            last_present = frame.present_ns;
            let pixel = reader.center_pixel(&frame);
            frames += 1;
            last = Some((frame.format, pixel));
            consumer.recycle(slot);
        }
        stop();
        let (copied, pointer_only, coalesced) = thread.join().unwrap();
        println!("read {frames} of {copied} copied; {pointer_only} pointer-only, {coalesced} coalesced; last {last:?}");
        assert!(frames > 0, "nothing was captured; the reason is in the log lines above");
    }

    #[test]
    fn tick_conversion_is_exact_and_does_not_overflow() {
        assert_eq!(ticks_to_ns(10_000_000, 10_000_000), 1_000_000_000);
        assert_eq!(ticks_to_ns(1, 3), 333_333_333);
        // A year of uptime at 10 MHz.
        let year = 365 * 24 * 3600i64;
        assert_eq!(ticks_to_ns(year * 10_000_000, 10_000_000), year as u64 * 1_000_000_000);
        assert_eq!(ticks_to_ns(-5, 10_000_000), 0);
    }
}
