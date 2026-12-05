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

#[inline(always)]
fn pixel(out: &mut [u8; 3], y: i32, cu: i32, cv: i32) {
    let l = y << 16;
    out[0] = clamp((l + RV * cv + HALF) >> 16);
    out[1] = clamp((l + GU * cu + GV * cv + HALF) >> 16);
    out[2] = clamp((l + BU * cu + HALF) >> 16);
}

/// Planes with their strides, chroma at half size, to packed RGB; the width
/// is even.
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
    for (row, line) in out.chunks_exact_mut(width * 3).enumerate() {
        let ys = &y[row * y_stride..][..width];
        let us = &u[(row / 2) * uv_stride..][..width / 2];
        let vs = &v[(row / 2) * uv_stride..][..width / 2];
        // Two pixels a chroma sample.
        let pairs = line.as_chunks_mut::<6>().0;
        for (((p, l), cu), cv) in pairs.iter_mut().zip(ys.as_chunks::<2>().0).zip(us).zip(vs) {
            let (cu, cv) = (i32::from(*cu) - 128, i32::from(*cv) - 128);
            let (a, b) = p.split_at_mut(3);
            pixel(a.try_into().expect("3"), i32::from(l[0]), cu, cv);
            pixel(b.try_into().expect("3"), i32::from(l[1]), cu, cv);
        }
    }
    out
}

/// As `to_rgb`, made `factor` times smaller on each side: each pixel the
/// average of a square of them (a last part row or column is left out).
#[allow(clippy::too_many_arguments)]
pub fn to_rgb_reduced(
    y: &[u8],
    y_stride: usize,
    u: &[u8],
    v: &[u8],
    uv_stride: usize,
    width: usize,
    height: usize,
    factor: usize,
) -> (Vec<u8>, usize, usize) {
    if factor <= 1 {
        return (
            to_rgb(y, y_stride, u, v, uv_stride, width, height),
            width,
            height,
        );
    }
    let (w, h) = ((width / factor).max(1), (height / factor).max(1));
    let f = factor.min(width).min(height);
    // Chroma squares: half as large, at least one sample.
    let cf = f.div_ceil(2);
    // Averages by multiplying: 16 fractional bits, sums of 255 at most each.
    let (n, cn) = (65536 / (f * f) as u32, 65536 / (cf * cf) as u32);
    let mut out = vec![0u8; w * h * 3];
    // Sums of the rows of a band, per column.
    let mut ysum = vec![0u32; w * f];
    let (mut usum, mut vsum) = (vec![0u32; w], vec![0u32; w]);
    for (row, line) in out.chunks_exact_mut(w * 3).enumerate() {
        ysum.fill(0);
        for r in row * f..row * f + f {
            for (s, l) in ysum.iter_mut().zip(&y[r * y_stride..][..w * f]) {
                *s += u32::from(*l);
            }
        }
        usum.fill(0);
        vsum.fill(0);
        let c0 = (row * f) / 2;
        for r in c0..c0 + cf {
            let (us, vs) = (&u[r * uv_stride..], &v[r * uv_stride..]);
            for col in 0..w {
                let x = (col * f) / 2;
                usum[col] += us[x..x + cf].iter().map(|&c| u32::from(c)).sum::<u32>();
                vsum[col] += vs[x..x + cf].iter().map(|&c| u32::from(c)).sum::<u32>();
            }
        }
        for (col, p) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let l: u32 = ysum[col * f..][..f].iter().sum();
            let round = |sum: u32, by: u32| ((sum * by + HALF as u32) >> 16) as i32;
            pixel(
                p,
                round(l, n),
                round(usum[col], cn) - 128,
                round(vsum[col], cn) - 128,
            );
        }
    }
    (out, w, h)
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

    #[test]
    fn reduced_is_the_average() {
        // Left half black, right half white, 12 x 6: by 3, 4 x 2.
        let pixels: Vec<u8> = (0..6 * 12)
            .flat_map(|i| if i % 12 < 6 { [0u8; 3] } else { [255; 3] })
            .collect();
        let yuv = to_yuv(&pixels, 12 * 3, 12, 6);
        let (back, w, h) = to_rgb_reduced(&yuv.y, 12, &yuv.u, &yuv.v, 6, 12, 6, 3);
        assert_eq!((w, h), (4, 2));
        let row: Vec<u8> = back[..4 * 3].iter().step_by(3).copied().collect();
        assert!(
            row[0] <= 1 && row[1] <= 1 && row[2] >= 254 && row[3] >= 254,
            "{row:?}"
        );
        // Grey where the square takes both.
        let (back, w, _) = to_rgb_reduced(&yuv.y, 12, &yuv.u, &yuv.v, 6, 12, 6, 4);
        assert_eq!(w, 3);
        assert!(back[3].abs_diff(128) <= 2, "{}", back[3]);
        // By one, as it was.
        let full = to_rgb(&yuv.y, 12, &yuv.u, &yuv.v, 6, 12, 6);
        assert_eq!(
            to_rgb_reduced(&yuv.y, 12, &yuv.u, &yuv.v, 6, 12, 6, 1).0,
            full
        );
    }
}
