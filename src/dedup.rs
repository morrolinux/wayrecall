//! Leaves out pictures that add nothing to the last one saved.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::time::Duration;

use crate::capture::pixels::RgbImage;

const BLOCK: usize = 32;

/// How much a level tolerates before saving again.
pub struct Policy {
    /// A change up to this share of the screen is small: a caret, a clock, a
    /// few letters.
    pub small: f64,
    /// Small changes are saved at most this often, so they are late, not lost.
    pub small_every: Duration,
    /// Any change is saved at most this often.
    pub every: Duration,
    /// Saved at least this often while capturing, changed or not.
    pub at_least: Duration,
}

pub const FULL: Policy = Policy {
    small: 0.005,
    small_every: Duration::from_secs(30),
    every: Duration::ZERO,
    at_least: Duration::from_secs(5 * 60),
};

/// Video: a small change costs little, so any is stored at once. A key
/// picture at each pack (see video.rs) stands for "saved at least".
pub const VIDEO: Policy = Policy {
    small: 0.0,
    small_every: Duration::ZERO,
    every: Duration::ZERO,
    at_least: Duration::MAX,
};

pub const THIN: Policy = Policy {
    small: 0.0,
    small_every: Duration::ZERO,
    every: Duration::from_secs(60),
    at_least: Duration::from_secs(10 * 60),
};

/// One hash per block, instead of keeping the picture.
pub struct Fingerprint {
    size: (u32, u32),
    blocks: Vec<u64>,
}

impl Fingerprint {
    pub fn of(image: &RgbImage) -> Self {
        let stride = image.width as usize * 3;
        let mut blocks = Vec::new();
        if stride > 0 {
            for rows in image.data.chunks(stride * BLOCK) {
                let mut hashers =
                    vec![DefaultHasher::new(); (image.width as usize).div_ceil(BLOCK)];
                for row in rows.chunks(stride) {
                    for (hasher, part) in hashers.iter_mut().zip(row.chunks(BLOCK * 3)) {
                        hasher.write(part);
                    }
                }
                blocks.extend(hashers.iter().map(Hasher::finish));
            }
        }
        Self {
            size: (image.width, image.height),
            blocks,
        }
    }

    /// Share of the blocks that differ.
    fn change(&self, other: &Self) -> f64 {
        if self.size != other.size {
            return 1.0;
        }
        let differing = self
            .blocks
            .iter()
            .zip(&other.blocks)
            .filter(|(a, b)| a != b)
            .count();
        differing as f64 / self.blocks.len().max(1) as f64
    }
}

struct Saved {
    print: std::rc::Rc<Fingerprint>,
    unix_ms: u64,
}

pub struct Dedup {
    policy: Policy,
    last: HashMap<String, Saved>,
}

impl Dedup {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            last: HashMap::new(),
        }
    }

    pub fn wants(&self, output: &str, print: &Fingerprint, unix_ms: u64) -> bool {
        let Some(last) = self.last.get(output) else {
            return true;
        };
        // The clock went back: start over.
        let Some(age) = unix_ms.checked_sub(last.unix_ms) else {
            return true;
        };
        let age = Duration::from_millis(age);
        if age >= self.policy.at_least {
            return true;
        }
        let change = last.print.change(print);
        if change == 0.0 {
            return false;
        }
        age >= self.policy.every && (change > self.policy.small || age >= self.policy.small_every)
    }

    /// To be called once the picture is safely stored.
    pub fn saved(&mut self, output: &str, print: std::rc::Rc<Fingerprint>, unix_ms: u64) {
        self.last
            .insert(output.to_owned(), Saved { print, unix_ms });
    }

    /// After a pause, the next picture is saved in any case.
    pub fn reset(&mut self) {
        self.last.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    /// A multiple of every slot length.
    const T: u64 = 1_796_119_200_000;
    const W: usize = 1000;

    fn picture() -> RgbImage {
        RgbImage {
            data: (0..W * 700 * 3).map(|i| (i % 251) as u8).collect(),
            width: W as u32,
            height: 700,
        }
    }

    fn print(image: &RgbImage) -> Rc<Fingerprint> {
        Rc::new(Fingerprint::of(image))
    }

    fn with_pixel(x: usize, y: usize) -> RgbImage {
        let mut image = picture();
        image.data[(y * W + x) * 3] ^= 1;
        image
    }

    #[test]
    fn every_pixel_counts() {
        let base = print(&picture());
        assert_eq!(base.blocks.len(), 32 * 22);
        for (x, y) in [(0, 0), (W - 1, 0), (0, 699), (W - 1, 699), (500, 350)] {
            let change = base.change(&print(&with_pixel(x, y)));
            assert_eq!(change, 1.0 / 704.0, "{x},{y}");
        }
        let black = |height: u32| RgbImage {
            data: vec![0; 64 * height as usize * 3],
            width: 64,
            height,
        };
        assert_eq!(print(&black(64)).change(&print(&black(64))), 0.0);
        assert_eq!(print(&black(64)).change(&print(&black(96))), 1.0);
    }

    #[test]
    fn unchanged_screens_are_left_out_for_a_while() {
        let mut d = Dedup::new(FULL);
        let same = print(&picture());
        assert!(d.wants("A", &same, T));
        // Not stored yet, for example after an error: still wanted.
        assert!(d.wants("A", &same, T));
        d.saved("A", same.clone(), T);
        assert!(!d.wants("A", &same, T + 299_000));
        assert!(d.wants("A", &same, T + 300_000));
        assert!(d.wants("B", &same, T + 1000));
        d.saved("C", same.clone(), T + 10_000);
        assert!(d.wants("C", &same, T + 5000), "clock went back");
        d.saved("A", same.clone(), T + 599_000);
        assert!(!d.wants("A", &same, T + 600_000), "a new slot is no reason");
        d.reset();
        assert!(d.wants("A", &same, T + 599_001));
    }

    #[test]
    fn small_changes_are_late_but_not_lost() {
        let mut d = Dedup::new(FULL);
        d.saved("A", print(&picture()), T);
        let small = print(&with_pixel(5, 5));
        assert!(!d.wants("A", &small, T + 5000));
        assert!(d.wants("A", &small, T + 30_000));
        // Small changes add up against the last one saved.
        let mut large = picture();
        for i in 0..8 {
            large.data[(40 * i * W + 10) * 3] ^= 1;
        }
        assert!(d.wants("A", &print(&large), T + 5000));
    }

    #[test]
    fn thin_is_once_a_minute_at_most() {
        let mut d = Dedup::new(THIN);
        let same = print(&picture());
        d.saved("A", same.clone(), T);
        let changed = print(&with_pixel(5, 5));
        assert!(!d.wants("A", &changed, T + 59_999));
        assert!(d.wants("A", &changed, T + 60_000));
        assert!(!d.wants("A", &same, T + 60_000));
        assert!(d.wants("A", &same, T + 600_000));
    }
}
