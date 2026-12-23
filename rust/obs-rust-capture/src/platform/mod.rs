//! The operating-system side of capture. Each backend provides:
//!
//! - `supported`: whether capture can work in this process;
//! - `list_monitors`: displays for the properties dialog;
//! - `graphics_adapter`: the GPU libobs renders on (graphics context entered);
//! - `run`: the capture thread's body, returning when asked to stop;
//! - `SharedTexture`: a published frame opened on libobs's device.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(not(windows))]
mod synthetic;
#[cfg(not(windows))]
pub use synthetic::*;

/// A display as offered in the properties dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// Persistent identifier, stored in the source's settings.
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
}
