//! Plays pieces of sound at their time.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use wayrecall_audio::RATE;

const PER_MS: u64 = RATE as u64 / 1000;

#[derive(Default)]
struct Mix {
    /// Where playing is, in samples since the epoch.
    at: u64,
    /// First sample and samples, per track and piece.
    clips: Vec<(u64, Vec<f32>)>,
    playing: bool,
}

impl Mix {
    fn fill(&mut self, out: &mut [f32], channels: usize) {
        out.fill(0.0);
        if !self.playing {
            return;
        }
        let frames = out.len() / channels.max(1);
        for (start, samples) in &self.clips {
            // The overlap of this buffer and the clip.
            let from = self.at.max(*start);
            let to = (self.at + frames as u64).min(start + samples.len() as u64);
            for t in from..to {
                let sample = samples[(t - start) as usize];
                let frame = (t - self.at) as usize * channels;
                for o in &mut out[frame..frame + channels] {
                    *o = (*o + sample).clamp(-1.0, 1.0);
                }
            }
        }
        self.at += frames as u64;
        let at = self.at;
        self.clips.retain(|(start, s)| start + s.len() as u64 > at);
    }
}

pub struct Player {
    mix: Arc<Mutex<Mix>>,
    /// Only while it is needed.
    stream: Option<cpal::Stream>,
    /// Pieces asked for, by id.
    asked: HashMap<u64, u64>,
    wanted: HashSet<(u64, String)>,
    next_id: u64,
}

impl Player {
    pub fn new() -> Self {
        Self {
            mix: Arc::default(),
            stream: None,
            asked: HashMap::new(),
            wanted: HashSet::new(),
            next_id: 0,
        }
    }

    fn mix(&self) -> std::sync::MutexGuard<'_, Mix> {
        self.mix.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn playing(&self) -> bool {
        self.mix().playing
    }

    /// Milliseconds since the epoch.
    pub fn at(&self) -> u64 {
        self.mix().at / PER_MS
    }

    pub fn play(&mut self, at: u64) -> Result<()> {
        self.stop();
        {
            let mut mix = self.mix();
            mix.at = at * PER_MS;
            mix.playing = true;
        }
        let opened = self.open();
        if opened.is_err() {
            self.mix().playing = false;
        }
        opened
    }

    fn open(&mut self) -> Result<()> {
        let device = cpal::default_host()
            .default_output_device()
            .context("no sound output")?;
        let channels = device.default_output_config()?.channels();
        let config = cpal::StreamConfig {
            channels,
            sample_rate: RATE,
            buffer_size: cpal::BufferSize::Default,
        };
        let mix = self.mix.clone();
        let stream = device.build_output_stream(
            config,
            move |out: &mut [f32], _: &_| {
                mix.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .fill(out, usize::from(channels));
            },
            |e| eprintln!("sound: {e}"),
            None,
        )?;
        stream.play()?;
        self.stream = Some(stream);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.stream = None;
        let mut mix = self.mix();
        mix.playing = false;
        mix.clips.clear();
        drop(mix);
        self.asked.clear();
        self.wanted.clear();
    }

    /// Whether this piece is still to be asked for, and under which id.
    pub fn want(&mut self, unix_ms: u64, track: &str) -> Option<u64> {
        if !self.wanted.insert((unix_ms, track.to_owned())) {
            return None;
        }
        self.next_id += 1;
        self.asked.insert(self.next_id, unix_ms);
        Some(self.next_id)
    }

    pub fn add(&mut self, id: u64, samples: Vec<f32>) {
        // Asked for before stopping: not wanted any more.
        if let Some(unix_ms) = self.asked.remove(&id) {
            self.mix().clips.push((unix_ms * PER_MS, samples));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_are_mixed_at_their_time() {
        let mut mix = Mix {
            at: 100,
            clips: vec![(98, vec![0.1; 4]), (103, vec![0.2; 2]), (103, vec![0.9; 9])],
            playing: true,
        };
        let mut out = vec![9.0; 12];
        mix.fill(&mut out, 2);
        let want = [0.1, 0.1, 0.1, 0.1, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.9, 0.9];
        assert!(
            out.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6),
            "{out:?}"
        );
        // The finished ones are gone.
        assert_eq!((mix.at, mix.clips.len()), (106, 1));
        mix.playing = false;
        mix.fill(&mut out, 2);
        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(mix.at, 106);
    }
}
