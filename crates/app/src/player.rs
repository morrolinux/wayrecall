//! Plays pieces of sound at their time.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use wayrecall_audio::RATE;

const PER_MS: u64 = RATE as u64 / 1000;

/// Faster than this, nothing is heard: only noise would be.
pub const HEARD_UP_TO: u64 = 2;
/// How much faster it can go: each step doubles.
pub const FASTEST: u64 = 128;

struct Clip {
    /// First sample, since the epoch.
    start: u64,
    track: String,
    samples: Vec<f32>,
}

impl Clip {
    fn end(&self) -> u64 {
        self.start + self.samples.len() as u64
    }
}

struct Mix {
    /// Where playing is, in samples since the epoch.
    at: u64,
    clips: Vec<Clip>,
    playing: bool,
    /// Samples of the recording for each one played.
    speed: u64,
    /// Tracks not heard.
    muted: HashSet<String>,
}

impl Default for Mix {
    fn default() -> Self {
        Self {
            at: 0,
            clips: Vec::new(),
            playing: false,
            speed: 1,
            muted: HashSet::new(),
        }
    }
}

impl Mix {
    fn fill(&mut self, out: &mut [f32], channels: usize) {
        out.fill(0.0);
        if !self.playing {
            return;
        }
        let frames = out.len() / channels.max(1);
        let speed = self.speed.max(1);
        let heard = speed <= HEARD_UP_TO;
        for clip in self
            .clips
            .iter()
            .filter(|c| heard && !self.muted.contains(&c.track))
        {
            // Faster, one sample in `speed`: higher, as a tape.
            for frame in 0..frames {
                let t = self.at + frame as u64 * speed;
                if t < clip.start || t >= clip.end() {
                    continue;
                }
                let sample = clip.samples[(t - clip.start) as usize];
                for o in &mut out[frame * channels..(frame + 1) * channels] {
                    *o = (*o + sample).clamp(-1.0, 1.0);
                }
            }
        }
        self.at += frames as u64 * speed;
        let at = self.at;
        self.clips.retain(|c| c.end() > at);
    }
}

pub struct Player {
    mix: Arc<Mutex<Mix>>,
    /// Only while it is needed.
    stream: Option<cpal::Stream>,
    /// Pieces asked for, by id: when, and of which track.
    asked: HashMap<u64, (u64, String)>,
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

    /// How many times faster than it was recorded.
    pub fn speed(&self) -> u64 {
        self.mix().speed
    }

    pub fn set_speed(&mut self, speed: u64) {
        self.mix().speed = speed.clamp(1, FASTEST);
    }

    /// Whether sound is heard at this speed.
    pub fn heard(&self) -> bool {
        self.speed() <= HEARD_UP_TO
    }

    /// The tracks not heard.
    pub fn mute(&mut self, tracks: &HashSet<String>) {
        let mut mix = self.mix();
        if mix.muted != *tracks {
            mix.muted = tracks.clone();
        }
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

    /// Stops, and as recorded when played again.
    pub fn pause(&mut self) {
        self.stop();
        self.set_speed(1);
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
        self.asked.insert(self.next_id, (unix_ms, track.to_owned()));
        Some(self.next_id)
    }

    pub fn add(&mut self, id: u64, samples: Vec<f32>) {
        // Asked for before stopping: not wanted any more.
        if let Some((unix_ms, track)) = self.asked.remove(&id) {
            self.mix().clips.push(Clip {
                start: unix_ms * PER_MS,
                track,
                samples,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(start: u64, track: &str, samples: Vec<f32>) -> Clip {
        Clip {
            start,
            track: track.to_owned(),
            samples,
        }
    }

    #[test]
    fn clips_are_mixed_at_their_time() {
        let mut mix = Mix {
            at: 100,
            clips: vec![
                clip(98, "a", vec![0.1; 4]),
                clip(103, "a", vec![0.2; 2]),
                clip(103, "b", vec![0.9; 9]),
            ],
            playing: true,
            ..Mix::default()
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

    #[test]
    fn faster_and_muted() {
        let ramp: Vec<f32> = (0..20).map(|i| i as f32 / 100.0).collect();
        let mut mix = Mix {
            at: 0,
            clips: vec![clip(0, "a", ramp), clip(0, "b", vec![0.5; 20])],
            playing: true,
            speed: 2,
            ..Mix::default()
        };
        mix.muted.insert("b".to_owned());
        let mut out = vec![0.0; 4];
        mix.fill(&mut out, 1);
        // One sample in two, and nothing of the muted track.
        let want = [0.0, 0.02, 0.04, 0.06];
        assert!(
            out.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6),
            "{out:?}"
        );
        assert_eq!(mix.at, 8);
        // Too fast to be heard: time goes on in silence.
        mix.speed = 4;
        mix.fill(&mut out, 1);
        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(mix.at, 24);
    }
}
