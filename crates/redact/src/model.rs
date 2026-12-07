//! How surprising a word is, against those usually on this screen.
//!
//! Counts of characters, alone, in twos and in threes, from the words
//! already read: in words, names and code few sequences come back often, in
//! a password made at random hardly any. Each word counts once however often
//! it was seen, and twos and threes only when found in several words unlike
//! each other: else a password read even once is learned as usual.
//! The three counts are mixed, so that the measure stays about the same
//! with little text read and with much.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use wayrecall_core::known::normalize;

/// With fewer words the counts say little: no word is judged.
pub const MIN_WORDS: usize = 2_000;

const START: u8 = 2;
const END: u8 = 3;
/// Weights of what follows two characters, one, and none.
const WEIGHTS: [f64; 3] = [0.6, 0.3, 0.1];
/// For characters never seen.
const SMOOTHING: f64 = 0.5;
/// Twos and threes of characters count only when in this many words not
/// alike: a password read once, or many times as OCR reads it a little
/// differently each time, must not teach its own sequences, or it is no
/// longer surprising.
const SUPPORT: u32 = 2;
/// A word at least this long that begins or ends another is the same word:
/// a field read as it was typed, or a word OCR cut in two.
const PIECE: usize = 6;
/// Words with this many characters in a row in common are the same word,
/// read each time with a different mistake.
const SHARED: usize = 8;

pub struct Model {
    threes: HashMap<u32, u32>,
    /// Times two characters were followed by any.
    before_two: HashMap<u32, u32>,
    twos: HashMap<u32, u32>,
    before_one: [u32; 256],
    ones: [u32; 256],
    total: f64,
    alphabet: f64,
    words: usize,
}

/// Characters around a word that are not part of it.
fn edge(c: char) -> bool {
    matches!(
        c,
        '.' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '`'
    )
}

/// The words of a text, without what surrounds them, with where they are.
pub(crate) fn words(text: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    let mut at = 0;
    text.split_inclusive(char::is_whitespace)
        .filter_map(move |piece| {
            let start = at;
            at += piece.len();
            let word = piece.trim_end_matches(char::is_whitespace);
            let trimmed = word.trim_start_matches(edge);
            let lead = word.len() - trimmed.len();
            let trimmed = trimmed.trim_end_matches(edge);
            (!trimmed.is_empty()).then(|| (start + lead..start + lead + trimmed.len(), trimmed))
        })
}

/// Words that may be a password: 6 to 40 printable ASCII characters with a
/// letter. Not numbers, paths, addresses or shell variables.
pub(crate) fn candidate(word: &str) -> bool {
    (6..=40).contains(&word.len())
        && word.bytes().all(|b| b.is_ascii_graphic())
        && word.bytes().any(|b| b.is_ascii_alphabetic())
        && !word.contains("://")
        && !word.starts_with(['/', '~', '$'])
}

impl Model {
    /// From lines of text: the more and the more varied, the better.
    pub fn train<'a>(lines: impl IntoIterator<Item = &'a str>) -> Self {
        let mut seen = HashSet::new();
        for line in lines {
            for (_, word) in words(line) {
                if (4..=40).contains(&word.len()) && word.is_ascii() {
                    seen.insert(word);
                }
            }
        }
        let seen: Vec<&str> = seen.into_iter().collect();
        let group = groups(&seen);
        // In how many groups of words each pair and three are.
        let mut members: HashMap<usize, Vec<&str>> = HashMap::new();
        for (word, g) in seen.iter().zip(&group) {
            members.entry(*g).or_default().push(word);
        }
        let (mut support3, mut support2) = (HashMap::new(), HashMap::new());
        for words in members.values() {
            let (mut threes, mut twos) = (HashSet::new(), HashSet::new());
            for word in words {
                for w in padded(word).windows(3) {
                    threes.insert(three(w));
                    twos.insert(two(&w[1..]));
                }
            }
            for t in threes {
                *support3.entry(t).or_insert(0u32) += 1;
            }
            for t in twos {
                *support2.entry(t).or_insert(0u32) += 1;
            }
        }
        let mut model = Self {
            threes: HashMap::new(),
            before_two: HashMap::new(),
            twos: HashMap::new(),
            before_one: [0; 256],
            ones: [0; 256],
            total: 0.0,
            alphabet: 0.0,
            words: seen.len(),
        };
        for word in seen {
            for w in padded(word).windows(3) {
                if support3.get(&three(w)).copied().unwrap_or(0) >= SUPPORT {
                    *model.threes.entry(three(w)).or_default() += 1;
                    *model.before_two.entry(two(w)).or_default() += 1;
                }
                if support2.get(&two(&w[1..])).copied().unwrap_or(0) >= SUPPORT {
                    *model.twos.entry(two(&w[1..])).or_default() += 1;
                    model.before_one[usize::from(w[1])] += 1;
                }
                model.ones[usize::from(w[2])] += 1;
                model.total += 1.0;
            }
        }
        // And one for every character never seen.
        model.alphabet = model.ones.iter().filter(|&&n| n > 0).count() as f64 + 1.0;
        model
    }

    /// Different words it was made from.
    pub fn words(&self) -> usize {
        self.words
    }

    /// Whether there was enough to judge by.
    pub fn ready(&self) -> bool {
        self.words >= MIN_WORDS
    }

    /// Bits a character, on average: how unlikely each character is after
    /// those before it. Words of the language and of code have 2 to 4,
    /// random strings 6 and more.
    pub fn surprise(&self, word: &str) -> f64 {
        let s = padded(word);
        let count = |map: &HashMap<u32, u32>, key| f64::from(map.get(&key).copied().unwrap_or(0));
        let mut bits = 0.0;
        for w in s.windows(3) {
            let [mut w3, mut w2, mut w1] = WEIGHTS;
            let one = f64::from(self.ones[usize::from(w[2])]);
            let p1 = (one + SMOOTHING) / (self.total + SMOOTHING * self.alphabet);
            let after_one = f64::from(self.before_one[usize::from(w[1])]);
            let p2 = if after_one > 0.0 {
                count(&self.twos, two(&w[1..])) / after_one
            } else {
                (w1, w2) = (w1 + w2, 0.0);
                0.0
            };
            let after_two = count(&self.before_two, two(w));
            let p3 = if after_two > 0.0 {
                count(&self.threes, three(w)) / after_two
            } else {
                // What was never seen says nothing: its weight goes lower.
                if w2 > 0.0 {
                    (w2, w3) = (w2 + w3, 0.0);
                } else {
                    (w1, w3) = (w1 + w3, 0.0);
                }
                0.0
            };
            bits -= (w3 * p3 + w2 * p2 + w1 * p1).log2();
        }
        bits / (s.len() - 2) as f64
    }
}

/// For each word, its group: the words alike once capitals and what OCR
/// mistakes for each other are set aside, beginning or ending one another,
/// or with a long piece in common.
fn groups(words: &[&str]) -> Vec<usize> {
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut keys: Vec<String> = Vec::new();
    let of: Vec<usize> = words
        .iter()
        .map(|w| {
            let key: String = w.chars().map(normalize).collect();
            *ids.entry(key.clone()).or_insert_with(|| {
                keys.push(key);
                keys.len() - 1
            })
        })
        .collect();
    let mut parent: Vec<usize> = (0..keys.len()).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let reversed: Vec<String> = keys.iter().map(|k| k.chars().rev().collect()).collect();
    for keys in [&keys, &reversed] {
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
        // The words this one begins with, shortest first.
        let mut within: Vec<usize> = Vec::new();
        for i in order {
            while within
                .last()
                .is_some_and(|&j| !keys[i].starts_with(&keys[j]))
            {
                within.pop();
            }
            if let Some(&j) = within.last().filter(|&&j| keys[j].len() >= PIECE) {
                let (a, b) = (root(&mut parent, i), root(&mut parent, j));
                parent[a] = b;
            }
            within.push(i);
        }
    }
    let mut first: HashMap<&str, usize> = HashMap::new();
    for (i, key) in keys.iter().enumerate() {
        for at in 0..(key.len() + 1).saturating_sub(SHARED) {
            let j = *first.entry(&key[at..at + SHARED]).or_insert(i);
            let (a, b) = (root(&mut parent, i), root(&mut parent, j));
            parent[a] = b;
        }
    }
    of.into_iter().map(|i| root(&mut parent, i)).collect()
}

fn padded(word: &str) -> Vec<u8> {
    let mut s = Vec::with_capacity(word.len() + 3);
    s.extend([START, START]);
    s.extend(word.bytes());
    s.push(END);
    s
}

fn three(w: &[u8]) -> u32 {
    u32::from(w[0]) << 16 | u32::from(w[1]) << 8 | u32::from(w[2])
}

fn two(w: &[u8]) -> u32 {
    u32::from(w[0]) << 8 | u32::from(w[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_without_their_edges() {
        let text = "(hello), x=1;  \"wh0d5\"\nend";
        let found: Vec<_> = words(text).map(|(r, w)| (w, &text[r])).collect();
        assert_eq!(
            found,
            [
                ("hello", "hello"),
                ("x=1", "x=1"),
                ("wh0d5", "wh0d5"),
                ("end", "end")
            ]
        );
    }
}
