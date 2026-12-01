//! Cuts a running track into pieces with the time they were heard.

use anyhow::Result;

use crate::{Writer, RATE};

/// A crash loses at most this much.
pub const LONGEST_MS: u64 = 30_000;
/// Samples that arrive this far from where they should are after a gap (or a
/// change of the clock), not just late.
const GAP_MS: u64 = 500;
/// Below this, about -80 dBFS, nothing at all was playing.
const SILENCE: f32 = 1e-4;
const PER_MS: u64 = RATE as u64 / 1000;

pub struct Piece {
    pub unix_ms: u64,
    /// Length in milliseconds.
    pub ms: u64,
    pub file: Vec<u8>,
}

struct Open {
    start: u64,
    samples: u64,
    /// When it has to end.
    limit: u64,
    peak: f32,
    writer: Writer,
}

/// One track. Pieces never cross a multiple of `slot_ms`.
pub struct Track {
    slot_ms: u64,
    /// Where the last piece ended.
    end: Option<u64>,
    open: Option<Open>,
}

impl Track {
    pub fn new(slot_ms: u64) -> Self {
        Self {
            slot_ms,
            end: None,
            open: None,
        }
    }

    /// Samples, the last of which were heard at `now`. Returns the pieces that
    /// are complete.
    pub fn push(&mut self, samples: &[f32], now: u64) -> Result<Vec<Piece>> {
        let mut done = Vec::new();
        let arrived = now.saturating_sub(samples.len() as u64 / PER_MS);
        let expected = match &self.open {
            Some(open) => Some(open.start + open.samples / PER_MS),
            None => self.end,
        };
        let mut start = arrived;
        match expected {
            Some(expected) if expected.abs_diff(arrived) <= GAP_MS => start = expected,
            _ => {
                done.extend(self.flush()?);
                self.end = None;
            }
        }
        let mut rest = samples;
        while !rest.is_empty() {
            let open = match &mut self.open {
                Some(open) => open,
                None => {
                    let to_slot = self.slot_ms - start % self.slot_ms;
                    self.open.insert(Open {
                        start,
                        samples: 0,
                        limit: to_slot.min(LONGEST_MS) * PER_MS,
                        peak: 0.0,
                        writer: Writer::new()?,
                    })
                }
            };
            let room = usize::try_from(open.limit - open.samples)?;
            let (now, later) = rest.split_at(rest.len().min(room));
            // Whatever the other side sent, the encoder gets proper samples.
            let clean: Vec<f32> = now
                .iter()
                .map(|s| {
                    if s.is_finite() {
                        s.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .collect();
            open.writer.push(&clean)?;
            open.peak = clean.iter().fold(open.peak, |p, s| p.max(s.abs()));
            open.samples += now.len() as u64;
            rest = later;
            if open.samples == open.limit {
                start = open.start + open.samples / PER_MS;
                done.extend(self.flush()?);
            }
        }
        Ok(done)
    }

    /// Ends the piece being recorded. `None` if there was nothing to hear.
    pub fn flush(&mut self) -> Result<Option<Piece>> {
        let Some(open) = self.open.take() else {
            return Ok(None);
        };
        let ms = open.samples / PER_MS;
        self.end = Some(open.start + ms);
        if open.peak < SILENCE || ms == 0 {
            return Ok(None);
        }
        Ok(Some(Piece {
            unix_ms: open.start,
            ms,
            file: open.writer.finish()?,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOT: u64 = 600_000;
    const T: u64 = 1_796_119_200_000;

    /// Sound in buffers of 100 ms, from `from`.
    fn play(track: &mut Track, from: u64, ms: u64, level: f32) -> Vec<(u64, u64)> {
        let buffer = vec![level; 4800];
        (0..ms / 100)
            .flat_map(|i| track.push(&buffer, from + (i + 1) * 100).unwrap())
            .map(|p| (p.unix_ms, p.ms))
            .collect()
    }

    fn end(track: &mut Track) -> Option<(u64, u64)> {
        track.flush().unwrap().map(|p| (p.unix_ms, p.ms))
    }

    #[test]
    fn pieces_follow_each_other() {
        let mut t = Track::new(SLOT);
        assert_eq!(
            play(&mut t, T, 65_000, 0.1),
            [(T, 30_000), (T + 30_000, 30_000)]
        );
        assert_eq!(end(&mut t), Some((T + 60_000, 5_000)));
        assert_eq!(end(&mut t), None);
    }

    #[test]
    fn pieces_end_with_the_slot() {
        let mut t = Track::new(SLOT);
        let from = T + SLOT - 10_050;
        assert_eq!(play(&mut t, from, 20_000, 0.1), [(from, 10_050)]);
        assert_eq!(end(&mut t), Some((T + SLOT, 9_950)));
    }

    #[test]
    fn gaps_and_clock_changes_start_again() {
        let mut t = Track::new(SLOT);
        play(&mut t, T, 5_000, 0.1);
        // Late, but nothing is missing.
        assert!(play(&mut t, T + 5_300, 1_000, 0.1).is_empty());
        // Suspended for a minute.
        assert_eq!(play(&mut t, T + 70_000, 1_000, 0.1), [(T, 6_000)]);
        // Set back.
        assert_eq!(play(&mut t, T - 9_000, 1_000, 0.1), [(T + 70_000, 1_000)]);
        assert_eq!(end(&mut t), Some((T - 9_000, 1_000)));
    }

    #[test]
    fn silence_is_left_out() {
        let mut t = Track::new(SLOT);
        assert!(play(&mut t, T, 60_000, 0.0).is_empty());
        assert_eq!(
            play(&mut t, T + 60_000, 30_000, 0.01),
            [(T + 60_000, 30_000)]
        );
        assert_eq!(end(&mut t), None);
    }

    #[test]
    fn bad_samples_do_no_harm() {
        let mut t = Track::new(SLOT);
        let bad = [f32::NAN, f32::INFINITY, -1e30, 0.5];
        t.push(&bad.repeat(1200), T + 100).unwrap();
        let piece = t.flush().unwrap().unwrap();
        let decoded = crate::decode(&piece.file, 48_000).unwrap();
        assert!(decoded.iter().all(|s| s.is_finite()));
    }
}
