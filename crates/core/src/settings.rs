//! How this PC records. Local and not signed.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

use crate::{check_version, time, VERSION};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    v: u32,
    /// Minutes after which a pack is closed, and can be read.
    pub slot_minutes: u64,
    /// Names of the screens to capture; all of them if empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screens: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            v: VERSION,
            slot_minutes: time::SLOT_MS / 60_000,
            screens: Vec::new(),
        }
    }
}

impl Settings {
    pub(crate) fn check(&self) -> Result<()> {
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
        Ok(())
    }

    pub fn slot_ms(&self) -> u64 {
        self.slot_minutes * 60_000
    }
}
