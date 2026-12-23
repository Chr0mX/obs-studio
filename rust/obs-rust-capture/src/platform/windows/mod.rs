//! DXGI desktop duplication on its own Direct3D 11 device.

mod display;
mod duplication;
mod shared;

pub use display::{find_monitor, list_monitors, sdr_white_nits};
pub use shared::SharedTexture;

use obs_sys::{gs_get_device_obj, gs_get_device_type, GS_DEVICE_DIRECT3D_11};
use windows::core::Interface;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;

pub use duplication::run;

use crate::engine::Graphics;

/// Identifies the GPU libobs renders on.
pub type AdapterId = LUID;

pub fn supported() -> Result<(), &'static str> {
    let _graphics = Graphics::enter();
    // SAFETY: the graphics context is entered.
    if unsafe { gs_get_device_type() } == GS_DEVICE_DIRECT3D_11 as i32 {
        Ok(())
    } else {
        Err("OBS is not using the Direct3D 11 renderer")
    }
}

/// The graphics context must be entered, and `supported` must have succeeded.
pub fn graphics_adapter() -> Option<AdapterId> {
    // SAFETY: under the Direct3D 11 renderer this is the ID3D11Device libobs
    // owns. It is only borrowed, and only while the context is held.
    unsafe {
        let raw = gs_get_device_obj();
        let device = ID3D11Device::from_raw_borrowed(&raw)?;
        let adapter = device.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?;
        Some(adapter.GetDesc().ok()?.AdapterLuid)
    }
}
