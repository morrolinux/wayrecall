//! Conversion from raw compositor buffers to upright, tightly packed RGB8.

use anyhow::{ensure, Result};

/// Memory layout of a pixel, named after byte order in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgrx,
    Rgbx,
    Rgb,
    Bgr,
    /// Little-endian u32, 10 bits per channel, red in the high bits.
    Xrgb2101010,
    /// Little-endian u32, 10 bits per channel, blue in the high bits.
    Xbgr2101010,
}

impl PixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb | Self::Bgr => 3,
            _ => 4,
        }
    }

    fn rgb(self, p: &[u8]) -> [u8; 3] {
        let word = || u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        let ten = |w: u32, shift: u32| ((w >> (shift + 2)) & 0xff) as u8;
        match self {
            Self::Bgrx | Self::Bgr => [p[2], p[1], p[0]],
            Self::Rgbx | Self::Rgb => [p[0], p[1], p[2]],
            Self::Xrgb2101010 => {
                let w = word();
                [ten(w, 20), ten(w, 10), ten(w, 0)]
            }
            Self::Xbgr2101010 => {
                let w = word();
                [ten(w, 0), ten(w, 10), ten(w, 20)]
            }
        }
    }
}

/// How the buffer is rotated or mirrored relative to what the user sees.
/// Values follow `wl_output.transform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    Normal,
    R90,
    R180,
    R270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl Transform {
    pub fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::R90 | Self::R270 | Self::Flipped90 | Self::Flipped270
        )
    }
}

pub struct RawImage<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub format: PixelFormat,
}

pub struct RgbImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

pub fn to_upright_rgb(raw: &RawImage, transform: Transform) -> Result<RgbImage> {
    let (bw, bh) = (raw.width, raw.height);
    let bpp = raw.format.bytes_per_pixel();
    ensure!(bw > 0 && bh > 0, "empty image");
    ensure!(
        raw.stride >= bw * bpp,
        "stride {} too small for width {bw}",
        raw.stride
    );
    // The last row does not need to be padded out to the full stride.
    let needed = raw.stride * (bh - 1) + bw * bpp;
    ensure!(
        raw.data.len() >= needed,
        "buffer has {} bytes, needs {needed}",
        raw.data.len()
    );

    let (w, h) = if transform.swaps_axes() {
        (bh, bw)
    } else {
        (bw, bh)
    };
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let (bx, by) = match transform {
                Transform::Normal => (x, y),
                Transform::R90 => (y, bh - 1 - x),
                Transform::R180 => (bw - 1 - x, bh - 1 - y),
                Transform::R270 => (bw - 1 - y, x),
                Transform::Flipped => (bw - 1 - x, y),
                Transform::Flipped90 => (y, x),
                Transform::Flipped180 => (x, bh - 1 - y),
                Transform::Flipped270 => (bw - 1 - y, bh - 1 - x),
            };
            let at = by * raw.stride + bx * bpp;
            out.extend_from_slice(&raw.format.rgb(&raw.data[at..at + bpp]));
        }
    }
    Ok(RgbImage {
        data: out,
        width: w as u32,
        height: h as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(
        data: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        format: PixelFormat,
    ) -> RawImage<'_> {
        RawImage {
            data,
            width,
            height,
            stride,
            format,
        }
    }

    #[test]
    fn decodes_every_format_to_the_same_colour() {
        let ten = |r: u32, g: u32, b: u32| ((r << 22) | (g << 12) | (b << 2)).to_le_bytes();
        let cases: [(PixelFormat, Vec<u8>); 6] = [
            (PixelFormat::Bgrx, vec![3, 2, 1, 0]),
            (PixelFormat::Rgbx, vec![1, 2, 3, 0]),
            (PixelFormat::Rgb, vec![1, 2, 3]),
            (PixelFormat::Bgr, vec![3, 2, 1]),
            (PixelFormat::Xrgb2101010, ten(1, 2, 3).to_vec()),
            (PixelFormat::Xbgr2101010, ten(3, 2, 1).to_vec()),
        ];
        for (format, data) in cases {
            let img =
                to_upright_rgb(&raw(&data, 1, 1, data.len(), format), Transform::Normal).unwrap();
            assert_eq!(img.data, [1, 2, 3], "{format:?}");
        }
    }

    #[test]
    fn skips_stride_padding_and_accepts_unpadded_last_row() {
        let data = [1, 1, 1, 99, 2, 2, 2];
        let img =
            to_upright_rgb(&raw(&data, 1, 2, 4, PixelFormat::Rgb), Transform::Normal).unwrap();
        assert_eq!(img.data, [1, 1, 1, 2, 2, 2]);
    }

    #[test]
    fn rejects_short_buffers_and_bad_strides() {
        assert!(
            to_upright_rgb(&raw(&[0; 5], 1, 2, 3, PixelFormat::Rgb), Transform::Normal).is_err()
        );
        assert!(
            to_upright_rgb(&raw(&[0; 64], 4, 2, 3, PixelFormat::Rgb), Transform::Normal).is_err()
        );
    }

    #[test]
    fn rotations_compose_back_to_identity() {
        // 3x2 image with a distinct value per pixel.
        let data: Vec<u8> = (0..6u8).flat_map(|v| [v, v, v]).collect();
        for (first, second) in [
            (Transform::R90, Transform::R270),
            (Transform::R270, Transform::R90),
            (Transform::R180, Transform::R180),
            (Transform::Flipped, Transform::Flipped),
            (Transform::Flipped90, Transform::Flipped90),
            (Transform::Flipped180, Transform::Flipped180),
            (Transform::Flipped270, Transform::Flipped270),
        ] {
            let a = to_upright_rgb(&raw(&data, 3, 2, 9, PixelFormat::Rgb), first).unwrap();
            let (w, h) = (a.width as usize, a.height as usize);
            let b = to_upright_rgb(&raw(&a.data, w, h, w * 3, PixelFormat::Rgb), second).unwrap();
            assert_eq!(b.data, data, "{first:?} then {second:?}");
        }
    }
}
