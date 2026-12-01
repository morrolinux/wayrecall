//! Cuts what is said on one track into utterances, at the pauses.

use anyhow::Result;

use crate::vad::{Vad, WINDOW};
use crate::RATE;

const WINDOW_MS: u64 = (WINDOW as u64) * 1000 / RATE as u64;
/// Speech starts above this, and goes on until it stays below the other.
const ON: f32 = 0.5;
const OFF: f32 = 0.35;
/// In windows: kept before and after, the pause that ends an utterance, the
/// shortest and the longest one.
const MARGIN: usize = 8;
const PAUSE: usize = 20;
const SHORTEST: usize = 8;
const LONGEST: usize = 625;
/// A long one is cut at the quietest point of its last 5 seconds.
const CUT_WITHIN: usize = 156;
/// Pieces further apart than this do not continue each other.
const GAP_MS: u64 = 100;

pub struct Speech {
    pub unix_ms: u64,
    pub samples: Vec<f32>,
}

impl Speech {
    pub fn ms(&self) -> u32 {
        (self.samples.len() as u64 * 1000 / u64::from(RATE)) as u32
    }
}

pub struct Listener {
    vad: Vad,
    cutter: Cutter,
    /// Less than a window.
    rest: Vec<f32>,
    /// Where the sound seen so far ends.
    end: u64,
}

impl Listener {
    pub fn new() -> Result<Self> {
        Ok(Self {
            vad: Vad::new()?,
            cutter: Cutter::default(),
            rest: Vec::new(),
            end: 0,
        })
    }

    /// The next piece of the track. Returns what is complete.
    pub fn push(&mut self, unix_ms: u64, samples: &[f32]) -> Result<Vec<Speech>> {
        let mut done = Vec::new();
        if self.end.abs_diff(unix_ms) > GAP_MS {
            done.extend(self.flush());
            self.cutter.start = unix_ms;
        }
        self.end = unix_ms + samples.len() as u64 * 1000 / u64::from(RATE);
        self.rest.extend_from_slice(samples);
        let rest = std::mem::take(&mut self.rest);
        let (windows, left) = rest.as_chunks::<WINDOW>();
        self.rest = left.to_vec();
        for window in windows {
            let p = self.vad.speech(window)?;
            done.extend(self.cutter.push(window, p));
        }
        Ok(done)
    }

    /// Nothing more is coming.
    pub fn flush(&mut self) -> Option<Speech> {
        self.rest.clear();
        self.end = 0;
        self.vad.reset();
        self.cutter.flush()
    }
}

#[derive(Default)]
struct Cutter {
    /// Time of the first window kept.
    start: u64,
    samples: Vec<f32>,
    /// One per window kept.
    likely: Vec<f32>,
    /// Within an utterance, which then starts with the first window.
    speaking: bool,
}

impl Cutter {
    fn push(&mut self, window: &[f32], p: f32) -> Option<Speech> {
        self.samples.extend_from_slice(window);
        self.likely.push(p);
        let n = self.likely.len();
        if !self.speaking {
            if p >= ON {
                self.speaking = true;
            } else if n > MARGIN {
                self.take(n - MARGIN);
            }
            return None;
        }
        let quiet = self.likely.iter().rev().take_while(|p| **p < OFF).count();
        if quiet >= PAUSE {
            self.speaking = false;
            let speech = self.take(n - PAUSE + MARGIN);
            let left = self.likely.len();
            if left > MARGIN {
                self.take(left - MARGIN);
            }
            return speech;
        }
        if n >= LONGEST {
            let from = n - CUT_WITHIN;
            let quietest = (from..n).min_by(|a, b| self.likely[*a].total_cmp(&self.likely[*b]))?;
            return self.take(quietest + 1);
        }
        None
    }

    /// Removes the first windows; they are returned if somebody speaks there.
    fn take(&mut self, windows: usize) -> Option<Speech> {
        let spoken = self.likely.drain(..windows).filter(|p| *p >= ON).count();
        let samples: Vec<f32> = self.samples.drain(..windows * WINDOW).collect();
        let unix_ms = self.start;
        self.start += windows as u64 * WINDOW_MS;
        (spoken >= SHORTEST).then_some(Speech { unix_ms, samples })
    }

    fn flush(&mut self) -> Option<Speech> {
        self.speaking = false;
        self.take(self.likely.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_796_119_200_000;

    /// Windows with that likelihood; start and windows of what comes out.
    fn run(cutter: &mut Cutter, parts: &[(usize, f32)]) -> Vec<(u64, usize)> {
        let mut out = Vec::new();
        for (n, p) in parts {
            for _ in 0..*n {
                out.extend(cutter.push(&[0.0; WINDOW], *p));
            }
        }
        out.iter()
            .map(|s| ((s.unix_ms - T) / WINDOW_MS, s.samples.len() / WINDOW))
            .collect()
    }

    fn cutter() -> Cutter {
        Cutter {
            start: T,
            ..Cutter::default()
        }
    }

    #[test]
    fn pauses_end_an_utterance() {
        let mut c = cutter();
        let out = run(
            &mut c,
            &[
                (100, 0.0),
                (50, 0.9),
                // Too short a pause.
                (PAUSE - 1, 0.1),
                (50, 0.9),
                (100, 0.0),
                (30, 0.9),
                (PAUSE, 0.0),
            ],
        );
        let first = 50 + PAUSE - 1 + 50;
        assert_eq!(
            out,
            [
                // Seven windows before the first spoken one are still there.
                (100 - MARGIN as u64, MARGIN + first + MARGIN),
                ((100 + first + 100 - MARGIN) as u64, MARGIN + 30 + MARGIN),
            ]
        );
        assert!(c.flush().is_none());
    }

    #[test]
    fn clicks_are_not_speech() {
        let mut c = cutter();
        assert!(run(&mut c, &[(50, 0.0), (SHORTEST - 1, 0.9), (50, 0.0)]).is_empty());
        assert!(run(&mut c, &[(5000, 0.4)]).is_empty());
        // Nothing piles up while nobody speaks.
        assert!(c.likely.len() <= MARGIN);
    }

    #[test]
    fn long_speech_is_cut_where_it_is_quiet() {
        let mut c = cutter();
        let out = run(&mut c, &[(600, 0.9), (1, 0.4), (200, 0.9)]);
        assert_eq!(out, [(0, 601)]);
        let last = c.flush().unwrap();
        assert_eq!(last.unix_ms, T + 601 * WINDOW_MS);
        assert_eq!(last.samples.len(), 200 * WINDOW);
    }

    #[test]
    fn never_longer_than_the_limit() {
        let mut c = cutter();
        let out = run(&mut c, &[(3000, 0.9)]);
        assert!(out.len() >= 4);
        assert!(out.iter().all(|(_, n)| *n <= LONGEST));
    }
}
