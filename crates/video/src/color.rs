//! RGB and YUV 4:2:0, full range, BT.709 coefficients: what the encoder is
//! told, so other decoders show the same colours.
//!
//! Fixed point with 16 fractional bits.

const KR: f64 = 0.2126;
const KB: f64 = 0.0722;
const KG: f64 = 1.0 - KR - KB;

const fn fix(v: f64) -> i32 {
    (v * 65536.0 + if v < 0.0 { -0.5 } else { 0.5 }) as i32
}

const YR: i32 = fix(KR);
const YG: i32 = fix(KG);
const YB: i32 = fix(KB);
// Cb = (B - Y) / (2 (1 - KB)), Cr = (R - Y) / (2 (1 - KR))
const UR: i32 = fix(-KR / (2.0 * (1.0 - KB)));
const UG: i32 = fix(-KG / (2.0 * (1.0 - KB)));
const UB: i32 = fix(0.5);
const VR: i32 = fix(0.5);
const VG: i32 = fix(-KG / (2.0 * (1.0 - KR)));
const VB: i32 = fix(-KB / (2.0 * (1.0 - KR)));
// Back: R = Y + 2 (1 - KR) Cr, B = Y + 2 (1 - KB) Cb, G from both.
const RV: i32 = fix(2.0 * (1.0 - KR));
const GU: i32 = fix(-2.0 * (1.0 - KB) * KB / KG);
const GV: i32 = fix(-2.0 * (1.0 - KR) * KR / KG);
const BU: i32 = fix(2.0 * (1.0 - KB));

const HALF: i32 = 1 << 15;

fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Planes of a picture of even size.
pub struct Yuv {
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

/// `rgb` is `stride` bytes a row; only the first `width` x `height` pixels,
/// both even, are taken.
pub fn to_yuv(rgb: &[u8], stride: usize, width: usize, height: usize) -> Yuv {
    let (cw, ch) = (width / 2, height / 2);
    let mut y = vec![0u8; width * height];
    let mut u = vec![0u8; cw * ch];
    let mut v = vec![0u8; cw * ch];
    for row in 0..ch {
        let top = &rgb[2 * row * stride..][..width * 3];
        let bottom = &rgb[(2 * row + 1) * stride..][..width * 3];
        for col in 0..cw {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (line, out_row) in [(top, 2 * row), (bottom, 2 * row + 1)] {
                for dx in 0..2 {
                    let p = &line[(2 * col + dx) * 3..][..3];
                    let (pr, pg, pb) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
                    y[out_row * width + 2 * col + dx] =
                        clamp((YR * pr + YG * pg + YB * pb + HALF) >> 16);
                    r += pr;
                    g += pg;
                    b += pb;
                }
            }
            // Sums of four: two more fractional bits.
            u[row * cw + col] = clamp(((UR * r + UG * g + UB * b + (HALF << 2)) >> 18) + 128);
            v[row * cw + col] = clamp(((VR * r + VG * g + VB * b + (HALF << 2)) >> 18) + 128);
        }
    }
    Yuv { y, u, v }
}

/// Planes with their strides, chroma at half size, to packed RGB.
#[allow(clippy::too_many_arguments)]
pub fn to_rgb(
    y: &[u8],
    y_stride: usize,
    u: &[u8],
    v: &[u8],
    uv_stride: usize,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 3];
    for row in 0..height {
        let ys = &y[row * y_stride..][..width];
        let us = &u[(row / 2) * uv_stride..];
        let vs = &v[(row / 2) * uv_stride..];
        let line = &mut out[row * width * 3..][..width * 3];
        for col in 0..width {
            let l = i32::from(ys[col]) << 16;
            let cu = i32::from(us[col / 2]) - 128;
            let cv = i32::from(vs[col / 2]) - 128;
            let p = &mut line[col * 3..][..3];
            p[0] = clamp((l + RV * cv + HALF) >> 16);
            p[1] = clamp((l + GU * cu + GV * cv + HALF) >> 16);
            p[2] = clamp((l + BU * cu + HALF) >> 16);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_of_flat_colours() {
        for rgb in [
            [0u8, 0, 0],
            [255, 255, 255],
            [200, 30, 90],
            [12, 180, 240],
            [128, 128, 128],
        ] {
            let pixels: Vec<u8> = rgb.iter().copied().cycle().take(4 * 4 * 3).collect();
            let yuv = to_yuv(&pixels, 4 * 3, 4, 4);
            let back = to_rgb(&yuv.y, 4, &yuv.u, &yuv.v, 2, 4, 4);
            for (a, b) in back.chunks(3).flat_map(|p| p.iter().zip(rgb.iter())) {
                assert!(a.abs_diff(*b) <= 1, "{rgb:?} came back as {:?}", &back[..3]);
            }
        }
    }
}
