//! Pointer shape decoding and the lock-free pointer position.

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum ShapeKind {
    /// 1 bpp AND mask followed by a 1 bpp XOR mask; the height covers both.
    Monochrome,
    /// 32 bpp BGRA with straight alpha.
    Color,
    /// 32 bpp BGR whose alpha byte selects replace (0) or XOR (0xFF).
    MaskedColor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    pub width: u32,
    pub height: u32,
    /// Tightly packed BGRA.
    pub bgra: Vec<u8>,
    /// Draw with an inverse-destination source factor, so that opaque white
    /// inverts the desktop, zero-alpha white paints white and opaque black
    /// paints black. This is the encoding `win-capture` uses.
    pub inverts: bool,
}

const PAINT_WHITE: [u8; 4] = [0xFF, 0xFF, 0xFF, 0x00];
const PAINT_BLACK: [u8; 4] = [0x00, 0x00, 0x00, 0xFF];
const INVERT: [u8; 4] = [0xFF; 4];
const TRANSPARENT: [u8; 4] = [0; 4];

/// Largest pointer edge accepted; Windows tops out at 256.
const MAX_EDGE: u32 = 1024;

/// Decodes a shape. `None` if the dimensions are implausible or `data` is too
/// short for them.
pub fn decode_shape(kind: ShapeKind, width: u32, height: u32, pitch: u32, data: &[u8]) -> Option<CursorImage> {
    let rows = if kind == ShapeKind::Monochrome {
        height / 2
    } else {
        height
    };
    let row_bytes = if kind == ShapeKind::Monochrome {
        width.div_ceil(8)
    } else {
        width.checked_mul(4)?
    };
    if width == 0 || rows == 0 || width > MAX_EDGE || rows > MAX_EDGE || pitch < row_bytes {
        return None;
    }
    let stored_rows = if kind == ShapeKind::Monochrome { rows * 2 } else { rows };
    let (w, h, pitch) = (width as usize, rows as usize, pitch as usize);
    // The last row need not be padded out to the full pitch.
    if data.len()
        < pitch
            .checked_mul(stored_rows as usize - 1)?
            .checked_add(row_bytes as usize)?
    {
        return None;
    }

    let mut bgra = Vec::with_capacity(w * h * 4);
    let inverts = match kind {
        ShapeKind::Monochrome => {
            let bit = |row: usize, x: usize| data[row * pitch + x / 8] >> (7 - x % 8) & 1 != 0;
            for y in 0..h {
                for x in 0..w {
                    bgra.extend_from_slice(&match (bit(y, x), bit(h + y, x)) {
                        (false, false) => PAINT_BLACK,
                        (false, true) => PAINT_WHITE,
                        (true, true) => INVERT,
                        (true, false) => TRANSPARENT,
                    });
                }
            }
            true
        }
        ShapeKind::Color => {
            for y in 0..h {
                bgra.extend_from_slice(&data[y * pitch..y * pitch + w * 4]);
            }
            false
        }
        ShapeKind::MaskedColor => {
            let pixels = || (0..h).flat_map(|y| data[y * pitch..y * pitch + w * 4].chunks_exact(4));
            // One blend state cannot both invert and paint arbitrary colours.
            // Text carets and crosshairs, the usual inverting pointers, only use
            // black and white, which the inverting encoding expresses exactly.
            let two_tone = pixels().all(|p| p[..3] == [0; 3] || p[..3] == [0xFF; 3]);
            for p in pixels() {
                let (xor, black) = (p[3] != 0, p[..3] == [0; 3]);
                bgra.extend_from_slice(&match (xor, black) {
                    (true, true) => TRANSPARENT,
                    (true, false) if two_tone => INVERT,
                    (false, true) => PAINT_BLACK,
                    (false, false) if two_tone => PAINT_WHITE,
                    // Multi-coloured shape: paint inverting pixels as solid.
                    _ => [p[0], p[1], p[2], 0xFF],
                });
            }
            two_tone
        }
    };
    Some(CursorImage {
        width,
        height: rows,
        bgra,
        inverts,
    })
}

/// Pointer position relative to the captured display, readable without a lock.
#[derive(Debug, Default)]
pub struct PointerPosition(AtomicU64);

impl PointerPosition {
    pub fn store(&self, x: i32, y: i32, visible: bool) {
        // 31 bits of y are ample: desktop coordinates are 16-bit in practice.
        let packed = u64::from(x as u32) << 32 | u64::from((y as u32) << 1) | u64::from(visible);
        self.0.store(packed, Ordering::Relaxed);
    }

    /// `None` while the pointer is hidden or on another display.
    pub fn load(&self) -> Option<(i32, i32)> {
        let packed = self.0.load(Ordering::Relaxed);
        (packed & 1 != 0).then_some(((packed >> 32) as i32, packed as i32 >> 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monochrome_truth_table() {
        // AND = 0011, XOR = 0101 -> black, white, transparent, invert.
        let image = decode_shape(ShapeKind::Monochrome, 4, 2, 4, &[0x30, 0, 0, 0, 0x50]).unwrap();
        assert_eq!((image.width, image.height, image.inverts), (4, 1, true));
        assert_eq!(image.bgra, [PAINT_BLACK, PAINT_WHITE, TRANSPARENT, INVERT].concat());
    }

    #[test]
    fn color_rows_are_repacked_without_padding() {
        let data = [1, 2, 3, 4, 9, 9, 9, 9, 5, 6, 7, 8];
        let image = decode_shape(ShapeKind::Color, 1, 2, 8, &data).unwrap();
        assert_eq!(image.bgra, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(!image.inverts);
    }

    #[test]
    fn two_tone_masked_color_inverts_exactly() {
        let data = [0, 0, 0, 0, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 255];
        let image = decode_shape(ShapeKind::MaskedColor, 4, 1, 16, &data).unwrap();
        assert!(image.inverts);
        assert_eq!(image.bgra, [PAINT_BLACK, PAINT_WHITE, TRANSPARENT, INVERT].concat());
    }

    #[test]
    fn colourful_masked_color_falls_back_to_alpha() {
        let data = [10, 20, 30, 0, 0, 0, 0, 255, 255, 255, 255, 255];
        let image = decode_shape(ShapeKind::MaskedColor, 3, 1, 12, &data).unwrap();
        assert!(!image.inverts);
        assert_eq!(image.bgra, [10, 20, 30, 255, 0, 0, 0, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn malformed_shapes_are_rejected() {
        assert_eq!(decode_shape(ShapeKind::Color, 2, 2, 8, &[0; 15]), None);
        assert_eq!(decode_shape(ShapeKind::Color, 2, 2, 7, &[0; 64]), None);
        assert_eq!(decode_shape(ShapeKind::Color, 0, 2, 8, &[0; 64]), None);
        assert_eq!(decode_shape(ShapeKind::Monochrome, 8, 1, 1, &[0; 64]), None);
        assert_eq!(decode_shape(ShapeKind::Color, u32::MAX, 1, u32::MAX, &[0; 64]), None);
    }

    #[test]
    fn position_round_trips_including_negatives() {
        let p = PointerPosition::default();
        assert_eq!(p.load(), None);
        for (x, y) in [(0, 0), (-12, -7), (7679, 4319), (-32768, 32767)] {
            p.store(x, y, true);
            assert_eq!(p.load(), Some((x, y)));
        }
        p.store(5, 5, false);
        assert_eq!(p.load(), None);
    }
}
