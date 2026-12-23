//! Drawing a captured texture. The colour and rotation rules match
//! `duplicator-monitor-capture.c`, so both sources render identically.

use std::ffi::CStr;

use obs_sys::*;

use crate::cursor::CursorImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Rotation {
    None,
    R90,
    R180,
    R270,
}

impl Rotation {
    /// Size on the desktop of a `width` x `height` texture.
    pub fn oriented(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::None | Self::R180 => (width, height),
            Self::R90 | Self::R270 => (height, width),
        }
    }

    /// Clockwise angle in radians and the translation that brings the rotated
    /// texture back to the origin. X points right, Y points down.
    fn transform(self, width: u32, height: u32) -> Option<(f32, f32, f32)> {
        let (w, h) = (width as f32, height as f32);
        match self {
            Self::None => None,
            Self::R90 => Some((90f32.to_radians(), h, 0.0)),
            Self::R180 => Some((180f32.to_radians(), w, h)),
            Self::R270 => Some((270f32.to_radians(), 0.0, w)),
        }
    }
}

/// Everything needed to interpret a frame's pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameFormat {
    /// Texture size, before rotation.
    pub width: u32,
    pub height: u32,
    pub rotation: Rotation,
    pub color_space: gs_color_space,
    /// The display's SDR reference white, in nits.
    pub sdr_white_nits: f32,
}

/// Picks the opaque effect's technique and multiplier.
fn color_technique(
    format: &FrameFormat,
    target: gs_color_space,
    force_sdr: bool,
    obs_sdr_white: f32,
) -> (&'static CStr, f32) {
    if format.color_space == GS_CS_709_SCRGB {
        if force_sdr {
            let nits = if target == GS_CS_709_SCRGB { obs_sdr_white } else { 80.0 };
            return (c"DrawMultiply", nits / format.sdr_white_nits);
        }
        match target {
            GS_CS_SRGB | GS_CS_SRGB_16F => (c"DrawMultiplyTonemap", 80.0 / obs_sdr_white),
            GS_CS_709_EXTENDED => (c"DrawMultiply", 80.0 / obs_sdr_white),
            _ => (c"Draw", 1.0),
        }
    } else if target == GS_CS_709_SCRGB {
        (c"DrawMultiply", obs_sdr_white / 80.0)
    } else {
        (c"Draw", 1.0)
    }
}

/// The colour space to report, given the renderer's preferences in order.
pub fn negotiate_color_space(captured: gs_color_space, preferred: &[gs_color_space]) -> gs_color_space {
    if preferred.contains(&captured) {
        captured
    } else {
        preferred.last().copied().unwrap_or(captured)
    }
}

/// Draws the desktop image.
///
/// # Safety
/// The graphics context must be entered, inside a source's `video_render`, and
/// `texture` must be a live texture that may be sampled right now.
pub unsafe fn draw_desktop(texture: *mut gs_texture_t, format: &FrameFormat, force_sdr: bool) {
    // SAFETY: the caller upholds the context and texture requirements; the base
    // effect and its parameters live as long as libobs.
    unsafe {
        let effect = obs_get_base_effect(OBS_EFFECT_OPAQUE);
        if effect.is_null() {
            return;
        }
        let (technique, multiplier) =
            color_technique(format, gs_get_color_space(), force_sdr, obs_get_video_sdr_white_level());

        let previous_srgb = gs_framebuffer_srgb_enabled();
        gs_enable_framebuffer_srgb(true);
        gs_enable_blending(false);

        let transform = format.rotation.transform(format.width, format.height);
        if let Some((angle, x, y)) = transform {
            gs_matrix_push();
            gs_matrix_translate3f(x, y, 0.0);
            gs_matrix_rotaa4f(0.0, 0.0, 1.0, angle);
        }

        gs_effect_set_float(gs_effect_get_param_by_name(effect, c"multiplier".as_ptr()), multiplier);
        gs_effect_set_texture_srgb(gs_effect_get_param_by_name(effect, c"image".as_ptr()), texture);
        while gs_effect_loop(effect, technique.as_ptr()) {
            gs_draw_sprite(texture, 0, 0, 0);
        }

        if transform.is_some() {
            gs_matrix_pop();
        }
        gs_enable_blending(true);
        gs_enable_framebuffer_srgb(previous_srgb);
    }
}

/// Draws the pointer with its top-left corner at `x`, `y`.
///
/// # Safety
/// As for [`draw_desktop`].
pub unsafe fn draw_cursor(texture: *mut gs_texture_t, inverts: bool, x: i32, y: i32) {
    // SAFETY: the caller upholds the context and texture requirements.
    unsafe {
        let effect = obs_get_base_effect(OBS_EFFECT_DEFAULT);
        if effect.is_null() {
            return;
        }
        let source_factor = if inverts {
            GS_BLEND_INVDSTCOLOR
        } else {
            GS_BLEND_SRCALPHA
        };
        while gs_effect_loop(effect, c"Draw".as_ptr()) {
            gs_blend_state_push();
            gs_blend_function_separate(source_factor, GS_BLEND_INVSRCALPHA, GS_BLEND_ONE, GS_BLEND_INVSRCALPHA);
            obs_source_draw(texture, x, y, 0, 0, false);
            gs_blend_state_pop();
        }
    }
}

/// Uploads a pointer image. Null on failure.
///
/// # Safety
/// The graphics context must be entered.
pub unsafe fn create_cursor_texture(image: &CursorImage) -> *mut gs_texture_t {
    let mut data = image.bgra.as_ptr();
    // SAFETY: `bgra` holds width * height * 4 bytes, the size libobs reads for
    // one BGRA level, and the upload finishes before the call returns.
    unsafe { gs_texture_create(image.width, image.height, GS_BGRA, 1, &mut data, 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(color_space: gs_color_space) -> FrameFormat {
        FrameFormat {
            width: 2560,
            height: 1440,
            rotation: Rotation::None,
            color_space,
            sdr_white_nits: 200.0,
        }
    }

    #[test]
    fn color_rules_match_win_capture() {
        let pick = |captured, target, force| color_technique(&format(captured), target, force, 300.0);
        assert_eq!(pick(GS_CS_SRGB, GS_CS_SRGB, false), (c"Draw", 1.0));
        assert_eq!(pick(GS_CS_SRGB, GS_CS_709_SCRGB, false), (c"DrawMultiply", 3.75));
        assert_eq!(pick(GS_CS_709_SCRGB, GS_CS_709_SCRGB, false), (c"Draw", 1.0));
        assert_eq!(
            pick(GS_CS_709_SCRGB, GS_CS_SRGB, false),
            (c"DrawMultiplyTonemap", 80.0 / 300.0)
        );
        assert_eq!(
            pick(GS_CS_709_SCRGB, GS_CS_709_EXTENDED, false),
            (c"DrawMultiply", 80.0 / 300.0)
        );
        assert_eq!(pick(GS_CS_709_SCRGB, GS_CS_SRGB, true), (c"DrawMultiply", 0.4));
        assert_eq!(pick(GS_CS_709_SCRGB, GS_CS_709_SCRGB, true), (c"DrawMultiply", 1.5));
    }

    /// The rotated texture must exactly cover (0,0)..(oriented size).
    #[test]
    fn rotation_maps_corners_onto_the_desktop() {
        let (w, h) = (1920u32, 1080u32);
        for rotation in [Rotation::R90, Rotation::R180, Rotation::R270] {
            let (angle, dx, dy) = rotation.transform(w, h).unwrap();
            let (ow, oh) = rotation.oriented(w, h);
            let corners = [(0.0, 0.0), (w as f32, 0.0), (0.0, h as f32), (w as f32, h as f32)];
            let mapped = corners.map(|(x, y): (f32, f32)| {
                (
                    x * angle.cos() - y * angle.sin() + dx,
                    x * angle.sin() + y * angle.cos() + dy,
                )
            });
            let min = mapped
                .iter()
                .fold((f32::MAX, f32::MAX), |m, p| (m.0.min(p.0), m.1.min(p.1)));
            let max = mapped
                .iter()
                .fold((f32::MIN, f32::MIN), |m, p| (m.0.max(p.0), m.1.max(p.1)));
            assert!(min.0.abs() < 0.01 && min.1.abs() < 0.01, "{rotation:?} {min:?}");
            assert!(
                (max.0 - ow as f32).abs() < 0.01 && (max.1 - oh as f32).abs() < 0.01,
                "{rotation:?} {max:?}"
            );
        }
    }

    #[test]
    fn color_space_negotiation() {
        assert_eq!(
            negotiate_color_space(GS_CS_709_SCRGB, &[GS_CS_SRGB, GS_CS_709_SCRGB]),
            GS_CS_709_SCRGB
        );
        assert_eq!(negotiate_color_space(GS_CS_709_SCRGB, &[GS_CS_SRGB]), GS_CS_SRGB);
        assert_eq!(negotiate_color_space(GS_CS_SRGB, &[]), GS_CS_SRGB);
    }
}
