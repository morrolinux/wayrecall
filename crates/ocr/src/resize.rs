//! Scaling into the planar, normalised form the networks take.

use crate::{Picture, Rect};

/// Bilinear, channels in BGR order. `out` has three planes of `pitch` by
/// `height`; what lies beyond `width` is left alone.
#[allow(clippy::too_many_arguments)]
pub fn planes(
    picture: &Picture,
    from: &Rect,
    width: usize,
    height: usize,
    pitch: usize,
    mean: [f32; 3],
    std: [f32; 3],
    out: &mut [f32],
) {
    let columns: Vec<(usize, usize, f32)> = (0..width)
        .map(|x| sample(x, width, from.left, from.width()))
        .collect();
    for y in 0..height {
        let (y0, y1, fy) = sample(y, height, from.top, from.height());
        let upper = &picture.data[y0 * picture.width * 3..][..picture.width * 3];
        let lower = &picture.data[y1 * picture.width * 3..][..picture.width * 3];
        for c in 0..3 {
            let plane = &mut out[c * pitch * height + y * pitch..][..width];
            // Plane 0 is blue.
            let channel = 2 - c;
            for (value, (x0, x1, fx)) in plane.iter_mut().zip(&columns) {
                let at = |row: &[u8], x: usize| f32::from(row[x * 3 + channel]);
                let top = at(upper, *x0) * (1.0 - fx) + at(upper, *x1) * fx;
                let bottom = at(lower, *x0) * (1.0 - fx) + at(lower, *x1) * fx;
                let mixed = top * (1.0 - fy) + bottom * fy;
                *value = (mixed / 255.0 - mean[c]) / std[c];
            }
        }
    }
}

/// The two source positions and the weight of the second.
fn sample(i: usize, size: usize, start: usize, len: usize) -> (usize, usize, f32) {
    let at = ((i as f32 + 0.5) * len as f32 / size as f32 - 0.5).max(0.0);
    let first = (at as usize).min(len - 1);
    (start + first, start + (first + 1).min(len - 1), at.fract())
}
