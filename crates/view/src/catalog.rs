//! Everything of one day, without the pictures and the sound themselves.

use std::collections::HashMap;

use anyhow::Result;
use wayrecall_core::event::{self, Event, Screen};
use wayrecall_core::pack::Level;
use wayrecall_core::store::{Found, Problem, Reader};
use wayrecall_core::{speech, text};

const DAY_MS: u64 = 86_400_000;

#[derive(Clone)]
pub struct Shot {
    pub unix_ms: u64,
    pub screen: String,
    /// Reduced pictures show the same, with less detail.
    pub full: bool,
    pub found: Found,
}

/// The text of a screen at one moment.
#[derive(Clone)]
pub struct Page {
    pub unix_ms: u64,
    pub screen: String,
    pub lines: Vec<text::Line>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub unix_ms: u64,
    pub ms: u32,
    pub track: String,
    pub text: String,
}

impl Said {
    pub fn end(&self) -> u64 {
        self.unix_ms + u64::from(self.ms)
    }
}

#[derive(Clone)]
pub struct Sound {
    pub unix_ms: u64,
    pub track: String,
    pub found: Found,
}

/// All sorted by time.
#[derive(Default)]
pub struct Day {
    pub shots: Vec<Shot>,
    pub pages: Vec<Page>,
    pub said: Vec<Said>,
    pub sounds: Vec<Sound>,
    pub events: Vec<(u64, Event)>,
}

impl Day {
    /// From any records; those of kinds not known here are left out.
    pub fn read(reader: &Reader, found: Vec<Found>) -> (Self, Vec<Problem>) {
        let (mut day, mut problems) = (Self::default(), Vec::new());
        for found in found {
            if let Err(e) = day.add(reader, &found) {
                problems.push(Problem {
                    entry: found.entry.clone(),
                    what: format!("{e:#}"),
                });
            }
        }
        day.sort();
        (day, problems)
    }

    fn add(&mut self, reader: &Reader, found: &Found) -> Result<()> {
        let (unix_ms, source) = (found.info.unix_ms, found.info.source.clone());
        match (found.entry.level, found.info.media.as_str()) {
            (level @ (Level::Full | Level::Thin), "image/jpeg")
            | (level @ Level::Full, crate::video::MEDIA) => self.shots.push(Shot {
                unix_ms,
                screen: source,
                full: level == Level::Full,
                found: found.clone(),
            }),
            (Level::Audio, "audio/ogg") => self.sounds.push(Sound {
                unix_ms,
                track: source,
                found: found.clone(),
            }),
            (Level::Text, text::MEDIA) => self.pages.push(Page {
                unix_ms,
                screen: source,
                lines: text::decode(&reader.read(found)?.data)?,
            }),
            (Level::Text, speech::MEDIA) => {
                for u in speech::decode(&reader.read(found)?.data)? {
                    self.said.push(Said {
                        unix_ms: u.unix_ms,
                        ms: u.ms,
                        track: source.clone(),
                        text: u.text,
                    });
                }
            }
            // One this program does not know, from a newer recorder, only
            // explains less.
            (Level::Text, event::MEDIA) => {
                if let Ok(event) = event::decode(&reader.read(found)?.data) {
                    self.events.push((unix_ms, event));
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn sort(&mut self) {
        // Of one moment, the full picture first.
        self.shots
            .sort_by(|a, b| (a.unix_ms, &a.screen, !a.full).cmp(&(b.unix_ms, &b.screen, !b.full)));
        self.pages.sort_by_key(|p| p.unix_ms);
        self.said.sort_by_key(|s| s.unix_ms);
        self.sounds.sort_by_key(|s| s.unix_ms);
        self.events.sort_by_key(|(at, _)| *at);
    }

    /// Pictures taken in `from..to`.
    pub fn shots_in(&self, from: u64, to: u64) -> &[Shot] {
        let start = self.shots.partition_point(|s| s.unix_ms < from);
        let end = self.shots.partition_point(|s| s.unix_ms < to);
        &self.shots[start..end.max(start)]
    }

    /// The last picture of a screen up to a moment: what it was showing, as
    /// unchanged pictures are not stored.
    pub fn shot_at(&self, screen: &str, at: u64, since: u64) -> Option<&Shot> {
        let end = self.shots.partition_point(|s| s.unix_ms <= at);
        let last = self.shots[..end]
            .iter()
            .rev()
            .take_while(|s| s.unix_ms >= since)
            .find(|s| s.screen == screen)?;
        // The full one, if the last is the reduced one of the same moment.
        let full = self.shots[..end]
            .iter()
            .rev()
            .take_while(|s| s.unix_ms >= last.unix_ms)
            .find(|s| s.screen == screen && s.full);
        Some(full.unwrap_or(last))
    }

    /// The text of a screen at a moment.
    pub fn page_at(&self, screen: &str, at: u64, since: u64) -> Option<&Page> {
        let end = self.pages.partition_point(|p| p.unix_ms <= at);
        self.pages[..end]
            .iter()
            .rev()
            .take_while(|p| p.unix_ms >= since)
            .find(|p| p.screen == screen)
    }

    /// Where the screens were, if it was noted.
    pub fn screens_at(&self, at: u64) -> Option<&[Screen]> {
        self.events
            .iter()
            .rev()
            .filter(|(t, _)| *t <= at)
            .find_map(|(_, e)| match e {
                Event::Screens(screens) => Some(screens.as_slice()),
                _ => None,
            })
    }
}

/// Days already read. Closed packs do not change, but more are added.
pub struct Catalog {
    reader: Reader,
    days: HashMap<u64, std::sync::Arc<Day>>,
}

impl Catalog {
    pub fn new(reader: Reader) -> Self {
        Self {
            reader,
            days: HashMap::new(),
        }
    }

    pub fn reader(&self) -> &Reader {
        &self.reader
    }

    pub fn refresh(&mut self) -> Result<()> {
        self.reader.refresh()?;
        // The last days may have grown.
        let last = self.days.keys().max().copied().unwrap_or(0);
        self.days.retain(|from, _| from + DAY_MS <= last);
        Ok(())
    }

    /// Everything in `from..to`, which the caller keeps the same for the same
    /// day.
    pub fn day(&mut self, from: u64, to: u64) -> (std::sync::Arc<Day>, Vec<Problem>) {
        if let Some(day) = self.days.get(&from) {
            return (day.clone(), Vec::new());
        }
        let (found, mut problems) = self.reader.find(from, to);
        let (day, unread) = Day::read(&self.reader, found);
        problems.extend(unread);
        let day = std::sync::Arc::new(day);
        self.days.insert(from, day.clone());
        (day, problems)
    }
}
