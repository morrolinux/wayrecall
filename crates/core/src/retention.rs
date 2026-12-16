//! How long each level is kept. Deleting needs no reading key.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

use crate::manifest::Entry;
use crate::pack::Level;
use crate::{check_version, time, Id, VERSION};

const DAY_MS: u64 = 86_400_000;

/// Whole UTC days to keep after the day of recording; absent means forever.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    v: u32,
    days: BTreeMap<Level, u32>,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            v: VERSION,
            days: BTreeMap::from([
                (Level::Full, 5),
                (Level::Thin, 90),
                (Level::Audio, 30),
                (Level::Text, 90),
            ]),
        }
    }
}

impl Retention {
    pub(crate) fn check(&self) -> Result<()> {
        check_version(self.v)?;
        ensure!(self.days.values().all(|d| *d > 0), "retention of no days");
        Ok(())
    }

    /// Text is the index of everything else, and is kept at least as long.
    pub(crate) fn check_order(&self) -> Result<()> {
        let rank = |level| self.days(level).map_or(u64::MAX, u64::from);
        for level in Level::ALL {
            ensure!(
                rank(level) <= rank(Level::Text),
                "{} would be kept longer than text, which cannot be: shorten it, or keep text longer",
                level.name()
            );
        }
        Ok(())
    }

    pub fn days(&self, level: Level) -> Option<u32> {
        self.days.get(&level).copied()
    }

    pub fn set(&mut self, level: Level, days: Option<u32>) -> Result<()> {
        match days {
            Some(days) => {
                ensure!(days > 0, "keep at least one day");
                self.days.insert(level, days);
            }
            None => {
                self.days.remove(&level);
            }
        }
        Ok(())
    }

    /// Start of the first day to keep; 0 when everything is.
    pub fn start(&self, level: Level, now_ms: u64) -> u64 {
        self.days(level).map_or(0, |days| {
            now_ms.saturating_sub(u64::from(days) * DAY_MS) / DAY_MS * DAY_MS
        })
    }

    /// Packs from before this day are to be deleted.
    pub fn cutoff(&self, level: Level, now_ms: u64) -> Option<String> {
        let keep = u64::from(self.days(level)?) * DAY_MS;
        // A clock this early is wrong: delete nothing.
        Some(time::day(now_ms.checked_sub(keep)?))
    }
}

/// What has been deleted on purpose, so that it is not reported missing, even
/// if the retention is made longer later: by the retention, or forgotten.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expired {
    before: BTreeMap<Level, String>,
    /// Packs forgotten by the user.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    forgotten: BTreeSet<Id>,
    /// The times they held, from and to in Unix milliseconds: also what the
    /// search index must drop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    spans: Vec<[u64; 2]>,
}

impl Expired {
    pub fn covers(&self, entry: &Entry) -> bool {
        self.forgotten.contains(&entry.pack)
            || self
                .before
                .get(&entry.level)
                .is_some_and(|day| entry.day < *day)
    }

    /// Packs forgotten, whatever their day.
    pub fn forgotten(&self) -> &BTreeSet<Id> {
        &self.forgotten
    }

    /// Times forgotten, oldest first.
    pub fn spans(&self) -> &[[u64; 2]] {
        &self.spans
    }

    /// Notes packs forgotten, and the time they held.
    pub(crate) fn forget(&mut self, packs: impl IntoIterator<Item = Id>, span: Option<[u64; 2]>) {
        self.forgotten.extend(packs);
        // One within another adds nothing.
        if let Some(span) =
            span.filter(|[from, to]| !self.spans.iter().any(|[f, t]| f <= from && to <= t))
        {
            self.spans.push(span);
            self.spans.sort_unstable();
        }
    }

    /// Packs of this level from before the day were deleted.
    pub fn before(&self, level: Level) -> Option<&str> {
        self.before.get(&level).map(String::as_str)
    }

    /// Never moves back. Whether anything changed.
    pub(crate) fn advance(&mut self, level: Level, day: &str) -> bool {
        let moved = self.before.get(&level).is_none_or(|old| **old < *day);
        if moved {
            self.before.insert(level, day.to_owned());
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoff_days() {
        let r = Retention::default();
        // 2026-12-06 00:00 UTC
        let now = 1_796_515_200_000;
        assert_eq!(r.cutoff(Level::Full, now).unwrap(), "2026-12-01");
        assert_eq!(r.cutoff(Level::Full, now - 1).unwrap(), "2026-11-30");
        assert_eq!(r.cutoff(Level::Full, 1000), None);
        let mut r = r;
        r.set(Level::Full, None).unwrap();
        assert_eq!(r.cutoff(Level::Full, now), None);
        assert!(r.set(Level::Full, Some(0)).is_err());
    }

    #[test]
    fn nothing_outlives_the_text() {
        let set = |level, days| {
            let mut r = Retention::default();
            r.set(level, days).unwrap();
            r.check_order().is_ok()
        };
        assert!(Retention::default().check_order().is_ok());
        assert!(set(Level::Audio, Some(90)));
        assert!(!set(Level::Audio, Some(91)));
        assert!(!set(Level::Full, None));
        assert!(!set(Level::Text, Some(89)));
        assert!(set(Level::Text, None));
    }

    #[test]
    fn expiry_never_moves_back() {
        let mut e = Expired::default();
        assert!(e.advance(Level::Full, "2026-12-01"));
        assert!(!e.advance(Level::Full, "2026-11-01"));
        assert!(!e.advance(Level::Full, "2026-12-01"));
        assert!(e.advance(Level::Full, "2027-01-01"));
    }
}
