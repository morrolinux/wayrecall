//! How much space the archive takes with the settings given: a light use of
//! the PC and a busy one, as far as can be told without the pictures.
//!
//! The figures come from screenshots of text encoded at each quality, and
//! agree with what a real archive grew by: 4 screens of 1920x1080, every 5
//! seconds at quality 85, took about 70 MiB of full pictures, 3 of reduced
//! ones and 0.5 of text per screen and hour, and 5 MiB of sound per track.
//!
//! As AV1 video (dev/bench/video.py, crates/video/examples/replay.rs), an hour
//! of the same screens took 5 to 15 MiB each: key pictures, one per screen and
//! pack, and little for each change.

use std::collections::BTreeMap;
use std::path::Path;

use jiff::civil::Date;

use wayrecall_core::pack::Level;
use wayrecall_core::retention::Retention;
use wayrecall_core::settings::{Codec, Settings};

const MB: f64 = 1024.0 * 1024.0;

/// The longest side of a reduced picture, and its quality: as the recorder.
const THIN_SIDE: f64 = 1280.0;
const THIN_QUALITY: u8 = 60;
/// Sound, while there is any: 24 kbit/s, with its container.
const SOUND_PER_HOUR: f64 = 24_000.0 / 8.0 * 3600.0 * 1.03;

/// Bits per pixel of a screenshot at quality 85: a quiet screen, a busy one.
const BITS: (f64, f64) = (0.6, 1.6);
/// Video: bits per pixel of a key picture, plain and full of text.
const KEY_BITS: (f64, f64) = (1.0, 1.8);
/// Video: bits per pixel of each picture of a busy screen, beside the keys.
const CHANGE_BITS: f64 = 0.08;

/// From least to most, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

impl std::ops::Add for Range {
    type Output = Range;
    fn add(self, other: Range) -> Range {
        Range {
            min: self.min + other.min,
            max: self.max + other.max,
        }
    }
}

impl Range {
    fn times(self, min: f64, max: f64) -> Range {
        Range {
            min: self.min * min,
            max: self.max * max,
        }
    }
}

/// What it is for.
pub struct Input<'a> {
    pub settings: &'a Settings,
    pub retention: &'a Retention,
    /// Width and height of each screen recorded.
    pub screens: &'a [[u32; 2]],
    /// At the PC, on average.
    pub hours_a_day: f64,
}

/// What each level takes, and whether it grows without end.
pub struct Estimate {
    pub levels: Vec<(Level, Range)>,
    pub total: Range,
    /// Some level is kept forever: what a year of it takes.
    pub forever: bool,
}

/// Size of a JPEG at this quality, against quality 85: measured.
fn quality(q: u8) -> f64 {
    const AT: [(f64, f64); 6] = [
        (1.0, 0.3),
        (30.0, 0.5),
        (60.0, 0.68),
        (85.0, 1.0),
        (95.0, 1.47),
        (100.0, 2.2),
    ];
    let q = f64::from(q.clamp(1, 100));
    let i = AT.iter().rposition(|(at, _)| *at <= q).unwrap_or(0);
    let Some(next) = AT.get(i + 1) else {
        return AT[i].1;
    };
    let (a, b) = (AT[i], *next);
    a.1 + (b.1 - a.1) * (q - a.0) / (b.0 - a.0)
}

/// Bytes an hour, at each level.
fn per_hour(level: Level, input: &Input) -> Range {
    let s = input.settings;
    let taken = 3600.0 / s.interval_seconds.max(0.25);
    let picture = |pixels: f64, q: u8| Range {
        min: pixels * BITS.0 * quality(q) / 8.0,
        max: pixels * BITS.1 * quality(q) / 8.0,
    };
    let tracks = s.audio.len() as f64;
    match level {
        Level::Full if s.codec == Codec::Av1 => {
            input.screens.iter().fold(Range::default(), |all, [w, h]| {
                let pixels = f64::from(*w) * f64::from(*h);
                // A key picture for each pack, whatever happens.
                let keys = 60.0 / s.slot_minutes.max(1) as f64;
                all + Range {
                    min: keys * pixels * KEY_BITS.0 / 8.0,
                    max: (keys * KEY_BITS.1 + taken * CHANGE_BITS) * pixels / 8.0,
                }
            })
        }
        Level::Full => input.screens.iter().fold(Range::default(), |all, [w, h]| {
            // Still: once in 5 minutes. Busy: most of those taken.
            let still = taken.min((0.05 * taken).max(12.0));
            let busy = (0.6 * taken).max(still);
            all + picture(f64::from(*w) * f64::from(*h), s.quality).times(still, busy)
        }),
        Level::Thin => input.screens.iter().fold(Range::default(), |all, [w, h]| {
            let (w, h) = (f64::from(*w), f64::from(*h));
            let scale = (THIN_SIDE / w.max(h).max(1.0)).min(1.0);
            // Once in 10 minutes, and once a minute at most.
            let (still, busy) = (taken.min(6.0), taken.min(60.0));
            all + picture(w * h * scale * scale, THIN_QUALITY).times(still, busy)
        }),
        Level::Audio => Range {
            // Silence is not kept: a quiet day has none.
            min: 0.0,
            max: tracks * SOUND_PER_HOUR,
        },
        Level::Text => {
            let screens = if s.ocr {
                input.screens.len() as f64
            } else {
                0.0
            };
            let heard = if s.transcription { tracks } else { 0.0 };
            Range {
                min: screens * 0.1 * MB,
                max: screens * 1.5 * MB + heard * 0.1 * MB,
            }
        }
    }
}

/// A year, for what is kept forever.
const YEAR: u32 = 365;

pub fn estimate(input: &Input) -> Estimate {
    let mut levels = Vec::new();
    let mut forever = false;
    for level in Level::ALL {
        let days = input.retention.days(level);
        forever |= days.is_none();
        let days = f64::from(days.unwrap_or(YEAR));
        // Kept for whole days after the one recorded: one more at most.
        let range = per_hour(level, input)
            .times(input.hours_a_day * days, input.hours_a_day * (days + 1.0));
        levels.push((level, range));
    }
    let total = levels.iter().fold(Range::default(), |all, (_, r)| all + *r);
    Estimate {
        levels,
        total,
        forever,
    }
}

/// What the packs of each day take, here or in the bucket, by the UTC day
/// they were recorded in: those deleted count no more. Read without any key.
pub fn by_day(store: &wayrecall_core::store::Store, archive: &Path) -> BTreeMap<Date, u64> {
    let mut days = BTreeMap::new();
    // Sent, and deleted here: in the bucket, unless expired.
    let sent = match store.storage() {
        Ok(Some(_)) => store.upload_state().map_or(0, |s| s.sent),
        _ => 0,
    };
    let expired = store.expired().unwrap_or_default();
    let devices = store.devices().unwrap_or_default();
    for device in devices {
        for (i, entry) in store
            .entries(&device)
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let Ok(day) = entry.day.parse::<Date>() else {
                continue;
            };
            let pack = archive.join("packs").join(format!("{}.pack", entry.pack));
            let len = match std::fs::metadata(pack) {
                Ok(meta) => meta.len(),
                Err(_) if (i as u64) < sent && !expired.covers(entry) => entry.len,
                Err(_) => continue,
            };
            *days.entry(day).or_default() += len;
        }
    }
    days
}

/// What the archive takes: its folder, and what is in the bucket.
pub fn in_all(store: &wayrecall_core::store::Store, archive: &Path) -> u64 {
    on_disk(archive) + in_bucket(store)
}

/// What is in the bucket and not here, if the archive goes to one.
pub fn in_bucket(store: &wayrecall_core::store::Store) -> u64 {
    match store.storage() {
        Ok(Some(_)) => wayrecall_core::remote::in_bucket(store).map_or(0, |(_, bytes)| bytes),
        _ => 0,
    }
}

/// What the folder takes now, all of it.
pub fn on_disk(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => on_disk(&entry.path()),
            Ok(t) if t.is_file() => entry.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// As people read sizes.
pub fn size(bytes: f64) -> String {
    let units = ["bytes", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes.max(0.0);
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{value:.0} bytes"),
        _ if value < 10.0 => format!("{value:.1} {}", units[unit]),
        _ => format!("{value:.0} {}", units[unit]),
    }
}

/// From least to most, as people read sizes.
pub fn range(r: Range) -> String {
    if r.max <= 0.0 {
        return "nothing".to_owned();
    }
    format!("{} – {}", size(r.min), size(r.max))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayrecall_core::settings::AudioSource;

    fn settings() -> Settings {
        let mut s = Settings::default();
        s.audio = vec![AudioSource::Mic, AudioSource::System];
        s
    }

    #[test]
    fn quality_follows_what_was_measured() {
        assert!((quality(85) - 1.0).abs() < 1e-9);
        assert!((quality(60) - 0.68).abs() < 1e-9);
        assert!(quality(70) > 0.68 && quality(70) < 1.0);
        assert!((quality(100) - 2.2).abs() < 1e-9);
        assert!(quality(1) > 0.0);
    }

    /// What a real archive grew by an hour, per level, is within the range.
    #[test]
    fn a_real_hour_is_within() {
        let mut s = settings();
        s.codec = Codec::Jpeg;
        let retention = Retention::default();
        let screens = [[1920, 1080]; 4];
        let input = Input {
            settings: &s,
            retention: &retention,
            screens: &screens,
            hours_a_day: 1.0,
        };
        for (level, seen) in [
            (Level::Full, 1800.0 / 6.4),
            (Level::Thin, 80.6 / 6.4),
            (Level::Audio, 62.8 / 6.4),
            (Level::Text, 14.1 / 6.4),
        ] {
            let r = per_hour(level, &input);
            assert!(
                r.min <= seen * MB && seen * MB <= r.max,
                "{level:?}: {} not in {}",
                size(seen * MB),
                range(r)
            );
        }
    }

    /// Screens of an hour as video, from a still one to a busy one.
    #[test]
    fn a_real_hour_of_video_is_within() {
        let s = settings();
        let retention = Retention::default();
        let screens = [[1920, 1080]];
        let input = Input {
            settings: &s,
            retention: &retention,
            screens: &screens,
            hours_a_day: 1.0,
        };
        let r = per_hour(Level::Full, &input);
        for seen in [5.4, 11.3, 14.8] {
            assert!(
                r.min <= seen * MB && seen * MB <= r.max,
                "{} not in {}",
                size(seen * MB),
                range(r)
            );
        }
        let mut jpeg = settings();
        jpeg.codec = Codec::Jpeg;
        let as_jpeg = per_hour(
            Level::Full,
            &Input {
                settings: &jpeg,
                ..input
            },
        );
        assert!(r.max * 3.0 < as_jpeg.max);
    }

    #[test]
    fn days_and_sources_count() {
        let mut s = settings();
        let mut retention = Retention::default();
        let screens = [[1920, 1080]];
        let total = |s: &Settings, retention: &Retention| {
            estimate(&Input {
                settings: s,
                retention,
                screens: &screens,
                hours_a_day: 8.0,
            })
        };
        let before = total(&s, &retention);
        assert!(!before.forever && before.total.min < before.total.max);
        retention.set(Level::Full, Some(10)).unwrap();
        assert!(total(&s, &retention).total.max > before.total.max);
        retention.set(Level::Thin, None).unwrap();
        assert!(total(&s, &retention).forever);
        s.audio.clear();
        let quiet = total(&s, &retention);
        let audio = quiet
            .levels
            .iter()
            .find(|(l, _)| *l == Level::Audio)
            .unwrap();
        assert_eq!(audio.1.max, 0.0);
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(size(512.0), "512 bytes");
        assert_eq!(size(1.5 * MB), "1.5 MiB");
        assert_eq!(size(300.0 * MB), "300 MiB");
        assert_eq!(size(2048.0 * MB), "2.0 GiB");
    }
}
