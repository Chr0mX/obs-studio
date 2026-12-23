//! Generated frames for testing the libobs integration without Windows. Every
//! frame is a solid colour carrying its sequence number in red and green.

use std::thread;
use std::time::Duration;

use obs_sys::*;

use super::Monitor;
use crate::cursor::{decode_shape, ShapeKind};
use crate::draw::{FrameFormat, Rotation};
use crate::engine::{now_ns, CaptureThread, FrameMeta};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

#[derive(Debug, Clone, Copy)]
pub struct AdapterId;

pub fn supported() -> Result<(), &'static str> {
    if cfg!(feature = "synthetic") {
        Ok(())
    } else {
        Err("display capture is only implemented for Windows")
    }
}

pub fn list_monitors() -> Vec<Monitor> {
    vec![Monitor {
        id: "SYNTHETIC".into(),
        name: "Synthetic".into(),
        x: 0,
        y: 0,
        width: WIDTH as i32,
        height: HEIGHT as i32,
        primary: true,
    }]
}

pub fn graphics_adapter() -> Option<AdapterId> {
    Some(AdapterId)
}

pub fn run(capture: &mut CaptureThread) {
    // A 4x4 opaque blue pointer parked at 8,8.
    if let Some(image) = decode_shape(ShapeKind::Color, 4, 4, 16, &[255, 0, 0, 255].repeat(16)) {
        capture.set_cursor(image);
    }
    capture.set_pointer(8, 8, true);

    let mut sequence = 0u64;
    while !capture.stopped() {
        let acquired = now_ns();
        sequence += 1;
        let Some(mut slot) = capture.producer.take_slot() else {
            break;
        };
        slot.frame = Some(FrameMeta {
            handle: 0xFF00_0000 | (sequence as u32 & 0xFFFF) << 8,
            generation: sequence,
            format: FrameFormat {
                width: WIDTH,
                height: HEIGHT,
                rotation: if capture.monitor_id.ends_with("-90") {
                    Rotation::R90
                } else {
                    Rotation::None
                },
                color_space: GS_CS_SRGB,
                sdr_white_nits: 80.0,
            },
            present_ns: acquired,
        });
        capture.publish(slot);
        capture.rest(true, acquired);
        thread::sleep(Duration::from_micros(100));
    }
}

#[derive(Debug)]
pub struct SharedTexture(*mut gs_texture_t);

impl SharedTexture {
    pub fn open(frame: &FrameMeta) -> Option<Self> {
        let pixels = vec![frame.handle; (WIDTH * HEIGHT) as usize];
        let mut data = pixels.as_ptr().cast::<u8>();
        // SAFETY: the engine has entered the graphics context, and `pixels`
        // holds one full BGRA level.
        let texture = unsafe { gs_texture_create(WIDTH, HEIGHT, GS_BGRA, 1, &mut data, 0) };
        (!texture.is_null()).then_some(Self(texture))
    }

    pub fn lock(&self) -> bool {
        true
    }

    pub fn unlock(&self) {}

    pub fn raw(&self) -> *mut gs_texture_t {
        self.0
    }
}

impl Drop for SharedTexture {
    fn drop(&mut self) {
        // SAFETY: the engine drops textures inside the graphics context.
        unsafe { gs_texture_destroy(self.0) };
    }
}
