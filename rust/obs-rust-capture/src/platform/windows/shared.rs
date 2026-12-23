//! Textures shared between the capture device and libobs's device.
//!
//! The mailbox already guarantees that a slot has one owner at a time. The keyed
//! mutex adds the GPU-side ordering: the reader's commands wait for the writer's
//! copy without either CPU thread waiting.

use std::sync::atomic::{AtomicU64, Ordering};

use obs_sys::*;
use windows::core::{Interface, Result, HRESULT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{IDXGIKeyedMutex, IDXGIResource};

use crate::engine::FrameMeta;

const KEY: u64 = 0;
const READER_TIMEOUT_MS: u32 = 2;
const WRITER_TIMEOUT_MS: u32 = 100;
const S_OK: HRESULT = HRESULT(0);

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The capture side's copy target for one slot.
pub struct SlotTexture {
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
    pub handle: u32,
    pub generation: u64,
    source: (u32, u32, DXGI_FORMAT),
}

impl SlotTexture {
    /// Whether frames described by `desc` can be copied into this texture.
    pub fn fits(&self, desc: &D3D11_TEXTURE2D_DESC) -> bool {
        self.source == (desc.Width, desc.Height, desc.Format)
    }

    pub fn create(device: &ID3D11Device, source: &D3D11_TEXTURE2D_DESC) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: source.Width,
            Height: source.Height,
            MipLevels: 1,
            ArraySize: 1,
            // libobs needs the typeless format to create its sRGB view.
            Format: match source.Format {
                DXGI_FORMAT_B8G8R8A8_UNORM => DXGI_FORMAT_B8G8R8A8_TYPELESS,
                other => other,
            },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32,
        };
        let mut texture = None;
        // SAFETY: `desc` is valid and `texture` receives an owned reference.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture: ID3D11Texture2D = texture.ok_or_else(windows::core::Error::empty)?;
        let mutex = texture.cast()?;
        // SAFETY: the texture was created shareable.
        let handle = unsafe { texture.cast::<IDXGIResource>()?.GetSharedHandle()? };
        Ok(Self {
            texture,
            mutex,
            // Handles of this kind are 32-bit values on every architecture.
            handle: handle.0 as usize as u32,
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            source: (source.Width, source.Height, source.Format),
        })
    }

    /// Queues a GPU copy of `frame` into this texture and submits it.
    pub fn copy_from(&self, context: &ID3D11DeviceContext, frame: &ID3D11Texture2D) -> Result<()> {
        // `IDXGIKeyedMutex::AcquireSync` reports WAIT_TIMEOUT and WAIT_ABANDONED
        // as success codes, which the wrapper method folds into `Ok`. Copying
        // without ownership would corrupt a frame on screen, so check the code.
        // SAFETY: calls the method through the interface's own vtable.
        let acquired = unsafe { (self.mutex.vtable().AcquireSync)(self.mutex.as_raw(), KEY, WRITER_TIMEOUT_MS) };
        if acquired != S_OK {
            return Err(windows::core::Error::from_hresult(acquired));
        }
        // SAFETY: `fits` was checked, so sizes match and formats share a type
        // group; both textures belong to `context`'s device.
        unsafe {
            context.CopyResource(&self.texture, frame);
            context.Flush();
            self.mutex.ReleaseSync(KEY)
        }
    }
}

/// A slot's texture opened on libobs's device. All methods, including `drop`,
/// need the graphics context, which the engine enters.
#[derive(Debug)]
pub struct SharedTexture(*mut gs_texture_t);

impl SharedTexture {
    pub fn open(frame: &FrameMeta) -> Option<Self> {
        // SAFETY: graphics context entered; libobs logs and returns null if the
        // handle cannot be opened.
        let texture = unsafe { gs_texture_open_shared(frame.handle) };
        (!texture.is_null()).then_some(Self(texture))
    }

    pub fn lock(&self) -> bool {
        // SAFETY: live texture, graphics context entered.
        unsafe { gs_texture_acquire_sync(self.0, KEY, READER_TIMEOUT_MS) == 0 }
    }

    pub fn unlock(&self) {
        // SAFETY: live texture, graphics context entered.
        unsafe { gs_texture_release_sync(self.0, KEY) };
    }

    pub fn raw(&self) -> *mut gs_texture_t {
        self.0
    }
}

impl Drop for SharedTexture {
    fn drop(&mut self) {
        // SAFETY: owned texture, graphics context entered.
        unsafe { gs_texture_destroy(self.0) };
    }
}
