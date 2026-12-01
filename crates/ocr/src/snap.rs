//! From the detector's boxes to whole lines.
//!
//! The detector cuts the same line in different places from one picture to
//! the next. Looking at what is drawn, every box on a line leads to the same
//! rectangle, so that a line is recognised when it comes again.

use std::collections::HashMap;

use crate::{Picture, Rect};

type Pixel = [u8; 3];

/// A box may grow sideways by this many times its height before giving up:
/// it is on a drawing or a coloured area, not on a line with margins.
const MAX_GROWTH: usize = 150;
/// How far past a line a vertical rule goes, where a letter does not.
const RULE: usize = 2;

/// Whole lines, each once. Boxes that cannot be brought to one stay as found.
pub fn lines(picture: &Picture, boxes: &[Rect]) -> Vec<Rect> {
    let mut found: Vec<Rect> = Vec::new();
    for place in boxes {
        // Most boxes are on a line that another one already led to.
        let inside = |r: &Rect| {
            r.left <= place.left + place.height() / 2
                && place.right <= r.right + place.height() / 2
                && r.top <= middle(place)
                && middle(place) < r.bottom
                && place.height() < 2 * r.height() + 8
        };
        if found.iter().any(inside) {
            continue;
        }
        let line = whole(picture, place).unwrap_or(*place);
        if !found.contains(&line) {
            found.push(line);
        }
    }
    found
}

fn middle(r: &Rect) -> usize {
    (r.top + r.bottom) / 2
}

/// Some room around the letters, as the recogniser was trained with.
pub fn with_margin(picture: &Picture, r: &Rect) -> Rect {
    let margin = r.height().div_ceil(5);
    Rect {
        left: r.left.saturating_sub(margin),
        top: r.top.saturating_sub(margin),
        right: (r.right + margin).min(picture.width),
        bottom: (r.bottom + margin).min(picture.height),
    }
}

fn pixel(picture: &Picture, x: usize, y: usize) -> Pixel {
    let at = (y * picture.width + x) * 3;
    [picture.data[at], picture.data[at + 1], picture.data[at + 2]]
}

/// The most common colour.
fn ground(picture: &Picture, r: &Rect) -> Pixel {
    let mut counts: HashMap<Pixel, usize> = HashMap::new();
    for y in r.top..r.bottom {
        let row = &picture.data[(y * picture.width + r.left) * 3..][..r.width() * 3];
        for p in row.as_chunks::<3>().0 {
            *counts.entry(*p).or_default() += 1;
        }
    }
    // Ties are settled by colour, to have one answer.
    counts
        .into_iter()
        .max_by_key(|(colour, n)| (*n, *colour))
        .map_or([0; 3], |(colour, _)| colour)
}

fn whole(picture: &Picture, place: &Rect) -> Option<Rect> {
    let ground = ground(picture, place);
    let place = &between_rules(picture, place, ground);
    let mut r = *place;
    // Wider may mean taller, and the other way round.
    for _ in 0..4 {
        let before = r;
        r = rows(picture, &r, place, ground)?;
        r = columns(picture, &r, place, ground)?;
        if r == before {
            return Some(r);
        }
    }
    Some(r)
}

/// A rule or border: one colour, going past the rows above and below.
fn is_rule(picture: &Picture, x: usize, r: &Rect, ground: Pixel) -> bool {
    let over = r.top.saturating_sub(RULE);
    let under = (r.bottom + RULE).min(picture.height);
    let colour = pixel(picture, x, r.top);
    colour != ground && (over..under).all(|y| pixel(picture, x, y) == colour)
}

/// The box without the rules it took in on either side.
fn between_rules(picture: &Picture, place: &Rect, ground: Pixel) -> Rect {
    let middle = (place.left + place.right) / 2;
    let rule = |x: &usize| is_rule(picture, *x, place, ground);
    Rect {
        left: (place.left..middle)
            .rfind(rule)
            .map_or(place.left, |x| x + 1),
        right: (middle..place.right).find(rule).unwrap_or(place.right),
        ..*place
    }
}

/// From the middle to the first blank row on either side.
fn rows(picture: &Picture, r: &Rect, place: &Rect, ground: Pixel) -> Option<Rect> {
    let blank = |y: usize| {
        let row = &picture.data[(y * picture.width + r.left) * 3..][..r.width() * 3];
        row.as_chunks::<3>().0.iter().all(|p| *p == ground)
    };
    let reach = place.height();
    let highest = place.top.saturating_sub(reach);
    let lowest = (place.bottom + reach).min(picture.height);
    // The middle may fall between lines, or on the gap of an "=".
    let start = (0..place.height())
        .map(|i| {
            let half = i.div_ceil(2);
            let m = middle(place);
            if i % 2 == 0 {
                m + half
            } else {
                m.saturating_sub(half)
            }
        })
        .find(|y| (place.top..place.bottom).contains(y) && !blank(*y))?;
    let mut top = start;
    while top > 0 && !blank(top - 1) {
        top -= 1;
        if top < highest {
            return None;
        }
    }
    let mut bottom = start + 1;
    while bottom < picture.height && !blank(bottom) {
        bottom += 1;
        if bottom > lowest {
            return None;
        }
    }
    Some(Rect { top, bottom, ..*r })
}

/// Sideways to the first gap clearly wider than a space. The height may be
/// that of a word without tall letters, barely more than a space is wide.
fn columns(picture: &Picture, r: &Rect, place: &Rect, ground: Pixel) -> Option<Rect> {
    let blank = |x: usize| (r.top..r.bottom).all(|y| pixel(picture, x, y) == ground);
    let rule = |x: usize| is_rule(picture, x, r, ground);
    let gap = (r.height() * 3 / 2).max(6);
    let reach = MAX_GROWTH * gap;
    let letters = |x: &usize| !blank(*x) && !rule(*x);
    // The last column with something on it before the gap.
    let mut left = (place.left..place.right).find(letters)?;
    let (mut x, mut run) = (left, 0);
    while x > 0 && run < gap && !rule(x - 1) {
        x -= 1;
        if blank(x) {
            run += 1;
        } else {
            run = 0;
            left = x;
            if place.left.saturating_sub(left) > reach {
                return None;
            }
        }
    }
    let mut right = (place.left..place.right).rfind(letters)? + 1;
    let (mut x, mut run) = (right, 0);
    while x < picture.width && run < gap && !rule(x) {
        if blank(x) {
            run += 1;
        } else {
            run = 0;
            right = x + 1;
            if right.saturating_sub(place.right) > reach {
                return None;
            }
        }
        x += 1;
    }
    if left >= right {
        return None;
    }
    Some(Rect { left, right, ..*r })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Drawing(Vec<u8>);
    const W: usize = 400;
    const H: usize = 100;

    impl Drawing {
        fn new() -> Self {
            Self(vec![255; W * H * 3])
        }

        fn fill(&mut self, r: Rect) {
            for y in r.top..r.bottom {
                self.0[(y * W + r.left) * 3..(y * W + r.right) * 3].fill(0);
            }
        }

        /// "Words" of 5-pixel letters with 1-pixel gaps, spaces of 8.
        fn line(&mut self, left: usize, top: usize, words: usize) -> Rect {
            let mut x = left;
            for word in 0..words {
                for letter in 0..5 {
                    // Not all letters are tall.
                    let high = top + if (word + letter) % 3 == 0 { 0 } else { 3 };
                    self.fill(rect(x, high, x + 5, top + 12));
                    x += 6;
                }
                x += 7;
            }
            rect(left, top, x - 8, top + 12)
        }

        fn lines(&self, boxes: &[Rect]) -> Vec<Rect> {
            let picture = Picture {
                data: &self.0,
                width: W,
                height: H,
            };
            lines(&picture, boxes)
        }
    }

    fn rect(left: usize, top: usize, right: usize, bottom: usize) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn every_box_leads_to_the_whole_line() {
        let mut d = Drawing::new();
        let line = d.line(40, 20, 4);
        let other = d.line(40, 36, 3);
        for b in [
            rect(36, 17, 80, 35),
            rect(60, 18, 100, 34),
            rect(70, 16, 200, 33),
        ] {
            assert_eq!(d.lines(&[b]), [line], "{b:?}");
        }
        let both = d.lines(&[
            rect(36, 17, 80, 35),
            rect(90, 17, 190, 35),
            rect(36, 34, 120, 50),
        ]);
        assert_eq!(both, [line, other]);
    }

    #[test]
    fn columns_stay_apart() {
        let mut d = Drawing::new();
        let first = d.line(10, 20, 3);
        let second = d.line(200, 20, 3);
        assert_eq!(
            d.lines(&[rect(8, 18, 120, 34), rect(198, 18, 320, 34)]),
            [first, second]
        );
        // A rule close to the text on either side is not part of it.
        d.fill(rect(196, 0, 197, H));
        d.fill(rect(second.right + 4, 0, second.right + 6, H));
        assert_eq!(d.lines(&[rect(190, 18, 320, 34)]), [second]);
    }

    #[test]
    fn boxes_that_lead_nowhere_stay() {
        let mut d = Drawing::new();
        // Noise without margins.
        d.fill(rect(0, 0, W, H));
        let b = rect(10, 10, 60, 30);
        assert_eq!(d.lines(&[b]), [b]);
        for b in [rect(0, 0, 3, 3), rect(W - 3, H - 3, W, H), rect(0, 0, W, H)] {
            assert_eq!(Drawing::new().lines(&[b]), [b]);
        }
    }
}
