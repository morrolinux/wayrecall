//! From the detector's probability map to boxes around lines.

use crate::Rect;

const PIXEL: f32 = 0.2;
const BOX: f32 = 0.4;
/// The network marks the core of a line: how far to grow it back.
const GROW: f32 = 1.4;
const MIN_PIXELS: usize = 10;
pub const MAX_BOXES: usize = 3000;

/// Boxes in a picture of `size`, from a map of `map` (width, height).
pub fn boxes(scores: &[f32], map: (usize, usize), size: (usize, usize)) -> Vec<Rect> {
    let (width, height) = map;
    let mut seen = vec![false; scores.len()];
    let mut found = Vec::new();
    let mut stack = Vec::new();
    for start in 0..scores.len() {
        if seen[start] || scores[start] < PIXEL {
            continue;
        }
        if found.len() >= MAX_BOXES {
            break;
        }
        seen[start] = true;
        stack.push(start);
        let (mut pixels, mut sum) = (0usize, 0.0f32);
        let mut r = Rect {
            left: width,
            top: height,
            right: 0,
            bottom: 0,
        };
        while let Some(i) = stack.pop() {
            let (x, y) = (i % width, i / width);
            pixels += 1;
            sum += scores[i];
            r.left = r.left.min(x);
            r.right = r.right.max(x + 1);
            r.top = r.top.min(y);
            r.bottom = r.bottom.max(y + 1);
            let mut visit = |j: usize| {
                if !seen[j] && scores[j] >= PIXEL {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 {
                visit(i - 1);
            }
            if x + 1 < width {
                visit(i + 1);
            }
            if y > 0 {
                visit(i - width);
            }
            if y + 1 < height {
                visit(i + width);
            }
        }
        if pixels < MIN_PIXELS || sum / (pixels as f32) < BOX {
            continue;
        }
        let (w, h) = (r.width() as f32, r.height() as f32);
        let grow = (w * h * GROW / (2.0 * (w + h))).round();
        let scale = |v: f32, from: usize, to: usize| {
            (v * to as f32 / from as f32).clamp(0.0, to as f32) as usize
        };
        let r = Rect {
            left: scale(r.left as f32 - grow, width, size.0),
            right: scale(r.right as f32 + grow, width, size.0),
            top: scale(r.top as f32 - grow, height, size.1),
            bottom: scale(r.bottom as f32 + grow, height, size.1),
        };
        if r.right > r.left + 2 && r.bottom > r.top + 2 {
            found.push(r);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_separate_lines_and_drops_noise() {
        let (w, h) = (64, 32);
        let mut map = vec![0.0; w * h];
        for y in 4..8 {
            for x in 10..50 {
                map[y * w + x] = 0.9;
            }
        }
        for y in 20..24 {
            for x in 0..64 {
                map[y * w + x] = 0.9;
            }
        }
        map[w * 30 + 3] = 0.9; // a speck
        let found = boxes(&map, (w, h), (128, 64));
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].left < 20 && found[0].right > 100 && found[0].top < 8);
        // Grown boxes stay inside the picture.
        assert_eq!((found[1].left, found[1].right), (0, 128));
        assert!(found[1].bottom <= 64);
        assert!(boxes(&[1.0; 4], (2, 2), (4, 4)).is_empty());
        assert!(boxes(&[], (0, 0), (4, 4)).is_empty());
    }
}
