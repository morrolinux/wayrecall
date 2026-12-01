//! Lines already read, by their pixels.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::OnceLock;

use crate::{Picture, Rect};

/// Pictures after which an unused line is forgotten.
const KEEP: u64 = 30;

#[derive(Default)]
pub struct Cache {
    lines: HashMap<u128, (u64, String)>,
    picture: u64,
}

impl Cache {
    pub fn next_picture(&mut self) {
        self.picture += 1;
        let oldest = self.picture.saturating_sub(KEEP);
        self.lines.retain(|_, (used, _)| *used >= oldest);
    }

    pub fn get(&mut self, key: u128) -> Option<String> {
        let (used, text) = self.lines.get_mut(&key)?;
        *used = self.picture;
        Some(text.clone())
    }

    pub fn put(&mut self, key: u128, text: String) {
        self.lines.insert(key, (self.picture, text));
    }
}

/// Hash of the pixels of a line.
pub fn key(picture: &Picture, line: &Rect) -> u128 {
    // Keyed per process, so that a web page cannot aim for collisions.
    static STATES: OnceLock<[RandomState; 2]> = OnceLock::new();
    let states = STATES.get_or_init(|| [RandomState::new(), RandomState::new()]);
    let mut hashers = [states[0].build_hasher(), states[1].build_hasher()];
    for hasher in &mut hashers {
        hasher.write_usize(line.width());
        hasher.write_usize(line.height());
        for y in line.top..line.bottom {
            hasher.write(row(picture, y, line.left, line.right));
        }
    }
    (u128::from(hashers[0].finish()) << 64) | u128::from(hashers[1].finish())
}

fn row<'a>(picture: &Picture<'a>, y: usize, left: usize, right: usize) -> &'a [u8] {
    let start = y * picture.width * 3;
    &picture.data[start + left * 3..start + right * 3]
}
