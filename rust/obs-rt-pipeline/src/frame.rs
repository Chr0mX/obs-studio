//! Frame description and pixel-format size arithmetic.

/// Pixel layouts this pipeline moves around.
///
/// `Bgra` is 8 bits per channel, 4 bytes per pixel (the layout most OBS sources
/// and Windows capture APIs deliver). `Nv12` is the 4:2:0 semi-planar layout that
/// hardware encoders (NVENC, QuickSync, AMF, VideoToolbox) consume directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra,
    Nv12,
}

impl PixelFormat {
    /// Exact byte size of one tightly packed frame, or `None` when the size
    /// cannot be represented or the format is invalid for the dimensions.
    ///
    /// NV12 requires even width and height: chroma is subsampled 2x2, so an odd
    /// dimension would leave a half-pixel of chroma with no defined value.
    pub fn frame_size(self, width: u32, height: u32) -> Option<usize> {
        if width == 0 || height == 0 {
            return None;
        }
        let w = usize::try_from(width).ok()?;
        let h = usize::try_from(height).ok()?;
        let luma = w.checked_mul(h)?;
        match self {
            PixelFormat::Bgra => luma.checked_mul(4),
            PixelFormat::Nv12 => {
                if width % 2 != 0 || height % 2 != 0 {
                    return None;
                }
                // Y plane: w*h bytes. Interleaved UV plane: w*h/2 bytes.
                luma.checked_add(luma / 2)
            }
        }
    }
}

/// One video frame. The pixel buffer is allocated once when the owning pool is
/// created and is reused for the life of the pool; it is never reallocated.
#[derive(Debug)]
pub struct Frame {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// Presentation timestamp in nanoseconds on the pipeline's [`crate::MonotonicClock`].
    pub pts_ns: u64,
    /// Monotonically increasing capture index, assigned by the producer.
    pub sequence: u64,
    pub(crate) buf: Vec<u8>,
}

impl Frame {
    pub(crate) fn with_capacity(format: PixelFormat, width: u32, height: u32, size: usize) -> Self {
        Self {
            format,
            width,
            height,
            pts_ns: 0,
            sequence: 0,
            buf: vec![0u8; size],
        }
    }

    /// Read-only view of the packed pixel data.
    pub fn data(&self) -> &[u8] {
        &self.buf
    }

    /// Mutable view of the packed pixel data, for the producer to fill.
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.buf
    }

    /// Byte length of the pixel buffer.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_size_is_four_bytes_per_pixel() {
        assert_eq!(PixelFormat::Bgra.frame_size(1920, 1080), Some(1920 * 1080 * 4));
    }

    #[test]
    fn nv12_size_is_three_halves_per_pixel() {
        assert_eq!(PixelFormat::Nv12.frame_size(1920, 1080), Some(1920 * 1080 * 3 / 2));
        assert_eq!(PixelFormat::Nv12.frame_size(2, 2), Some(6));
    }

    #[test]
    fn nv12_rejects_odd_dimensions() {
        assert_eq!(PixelFormat::Nv12.frame_size(1921, 1080), None);
        assert_eq!(PixelFormat::Nv12.frame_size(1920, 1081), None);
    }

    #[test]
    fn zero_and_overflowing_sizes_are_rejected() {
        assert_eq!(PixelFormat::Bgra.frame_size(0, 1080), None);
        assert_eq!(PixelFormat::Bgra.frame_size(u32::MAX, u32::MAX), None);
    }
}
