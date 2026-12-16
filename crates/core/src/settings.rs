//! How this PC records. Local and not signed.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

use crate::control::{LONGEST_FORGET_MINUTES, LONGEST_PAUSE_MINUTES};
use crate::{check_version, time, VERSION};

/// What is heard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioSource {
    /// The microphone.
    Mic,
    /// What the PC plays.
    System,
}

/// How the full pictures of the screens are stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    /// One AV1 video a screen and pack: a fifth of the space.
    #[default]
    Av1,
    /// One JPEG a picture: colour a little sharper, five times the space.
    Jpeg,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Self::Av1 => "av1",
            Self::Jpeg => "jpeg",
        }
    }
}

/// Seconds between screenshots: no less, and no more.
pub const INTERVAL: std::ops::RangeInclusive<f64> = 0.25..=600.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    v: u32,
    /// Minutes after which a pack is closed, and can be read.
    pub slot_minutes: u64,
    /// Names of the screens to capture; all of them if empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screens: Vec<String>,
    /// Seconds between screenshots.
    #[serde(default = "interval")]
    pub interval_seconds: f64,
    /// Whether the text on the screen is read, to be searched.
    #[serde(default = "yes")]
    pub ocr: bool,
    /// How full pictures are stored. Reduced ones are JPEG in any case.
    #[serde(default)]
    pub codec: Codec,
    /// JPEG quality, 1 to 100.
    #[serde(default = "quality")]
    pub quality: u8,
    /// What is heard and recorded; nothing if empty. Other people too.
    #[serde(default)]
    pub audio: Vec<AudioSource>,
    /// Whether what is said is written down, if heard.
    #[serde(default = "yes")]
    pub transcription: bool,
    /// Minutes offered to pause recording, in the tray and the app.
    #[serde(default = "offered")]
    pub pause_minutes: Vec<u32>,
    /// Minutes offered to forget.
    #[serde(default = "offered")]
    pub forget_minutes: Vec<u32>,
}

/// Choices of minutes offered, at most.
pub const OFFERED: usize = 5;

fn offered() -> Vec<u32> {
    vec![5, 30, 60]
}

fn interval() -> f64 {
    5.0
}

fn yes() -> bool {
    true
}

fn quality() -> u8 {
    85
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            v: VERSION,
            slot_minutes: time::SLOT_MS / 60_000,
            screens: Vec::new(),
            interval_seconds: interval(),
            ocr: true,
            codec: Codec::default(),
            quality: quality(),
            audio: Vec::new(),
            transcription: true,
            pause_minutes: offered(),
            forget_minutes: offered(),
        }
    }
}

impl Settings {
    pub fn check(&self) -> Result<()> {
        check_version(self.v)?;
        // They all divide a day: a pack belongs to one.
        ensure!(
            [1, 2, 5, 10].contains(&self.slot_minutes),
            "packs last 1, 2, 5 or 10 minutes"
        );
        ensure!(
            self.screens.iter().all(|s| !s.trim().is_empty()),
            "a screen without a name"
        );
        ensure!(
            INTERVAL.contains(&self.interval_seconds),
            "screenshots are taken every {} to {} seconds",
            INTERVAL.start(),
            INTERVAL.end()
        );
        ensure!(
            (1..=100).contains(&self.quality),
            "the quality goes from 1 to 100"
        );
        let mut audio = self.audio.clone();
        audio.sort();
        audio.dedup();
        ensure!(audio.len() == self.audio.len(), "a source of audio twice");
        for (what, minutes, longest) in [
            ("pause", &self.pause_minutes, LONGEST_PAUSE_MINUTES),
            ("forget", &self.forget_minutes, LONGEST_FORGET_MINUTES),
        ] {
            ensure!(
                (1..=OFFERED).contains(&minutes.len()),
                "1 to {OFFERED} choices of minutes to {what}"
            );
            ensure!(
                minutes.iter().all(|m| (1..=longest).contains(m)),
                "minutes to {what}: from 1 to {longest}"
            );
            ensure!(
                minutes.windows(2).all(|w| w[0] < w[1]),
                "minutes to {what}: each once, shortest first"
            );
        }
        Ok(())
    }

    pub fn slot_ms(&self) -> u64 {
        self.slot_minutes * 60_000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minutes_offered() {
        let old: Settings = serde_json::from_str(r#"{"v":1,"slot_minutes":5}"#).unwrap();
        assert_eq!(old.pause_minutes, [5, 30, 60]);
        assert_eq!(old.forget_minutes, [5, 30, 60]);
        old.check().unwrap();
        let with = |pause: &[u32], forget: &[u32]| Settings {
            pause_minutes: pause.to_vec(),
            forget_minutes: forget.to_vec(),
            ..Settings::default()
        };
        assert!(with(&[1, 1440], &[10]).check().is_ok());
        assert!(with(&[], &[10]).check().is_err());
        assert!(with(&[1, 2, 3, 4, 5, 6], &[10]).check().is_err());
        assert!(with(&[0], &[10]).check().is_err());
        assert!(with(&[10], &[1441]).check().is_err());
        assert!(with(&[30, 5], &[10]).check().is_err());
        assert!(with(&[5, 5], &[10]).check().is_err());
    }
}
