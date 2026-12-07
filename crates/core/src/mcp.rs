//! What an MCP client may see: of which time, and with what hidden. Local and
//! not signed, as the settings of the recorder.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

use crate::{check_version, VERSION};

/// The time an MCP client may read. Nothing outside it is answered.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Exposure {
    /// The last hours, up to the moment of each question.
    Recent { hours: u32 },
    /// Between two moments, in milliseconds since 1970.
    Between { from_ms: u64, to_ms: u64 },
}

/// At most a year back: more is not a window.
pub const MAX_HOURS: u32 = 366 * 24;

impl Exposure {
    /// From and to, at `now_ms`.
    pub fn window(&self, now_ms: u64) -> (u64, u64) {
        match *self {
            Self::Recent { hours } => (now_ms.saturating_sub(u64::from(hours) * 3_600_000), now_ms),
            Self::Between { from_ms, to_ms } => (from_ms, to_ms.min(now_ms)),
        }
    }

    pub fn check(&self) -> Result<()> {
        match *self {
            Self::Recent { hours } => ensure!(
                (1..=MAX_HOURS).contains(&hours),
                "the last 1 to {MAX_HOURS} hours"
            ),
            Self::Between { from_ms, to_ms } => ensure!(from_ms < to_ms, "the period is empty"),
        }
        Ok(())
    }
}

/// Which of the ways of finding secrets are used. All by default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Redaction {
    /// PEM and OpenSSH private keys.
    pub private_keys: bool,
    /// Keys in a known format (GitHub, AWS, Anthropic, JWT...) and what
    /// follows Authorization, Bearer or Basic.
    pub tokens: bool,
    /// The value after a name: `password: x`, `DB_PASSWORD=x`, `--token x`,
    /// `user:password@host`.
    pub named: bool,
    /// Card numbers that pass the Luhn check.
    pub cards: bool,
    /// IBANs that pass their check.
    pub ibans: bool,
    /// This archive's passphrase and recovery key, and age secret keys.
    pub archive_keys: bool,
    /// Long strings that look random, of at least `random_chars`.
    pub random: bool,
    pub random_chars: u32,
    /// Shorter words unlike those usually on this screen: more surprising,
    /// on average, than `unusual_bits` a character.
    pub unusual: bool,
    pub unusual_bits: f64,
    /// The word after a label such as "Password" or "PIN", or under it,
    /// when more surprising than `label_bits`.
    pub labels: bool,
    pub label_bits: f64,
    /// Passwords given to be recognised.
    pub known: bool,
}

pub const RANDOM_CHARS: std::ops::RangeInclusive<u32> = 12..=64;
pub const BITS: std::ops::RangeInclusive<f64> = 2.0..=14.0;

impl Default for Redaction {
    fn default() -> Self {
        Self {
            private_keys: true,
            tokens: true,
            named: true,
            cards: true,
            ibans: true,
            archive_keys: true,
            random: true,
            random_chars: 20,
            unusual: true,
            unusual_bits: 6.0,
            labels: true,
            label_bits: 4.5,
            known: true,
        }
    }
}

impl Redaction {
    pub fn check(&self) -> Result<()> {
        ensure!(
            RANDOM_CHARS.contains(&self.random_chars),
            "random strings of {} to {} characters",
            RANDOM_CHARS.start(),
            RANDOM_CHARS.end()
        );
        for bits in [self.unusual_bits, self.label_bits] {
            ensure!(
                BITS.contains(&bits),
                "from {} to {} bits a character",
                BITS.start(),
                BITS.end()
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mcp {
    v: u32,
    /// Whether the app starts the server when it is unlocked. It does not
    /// unless asked.
    #[serde(default)]
    pub autostart: bool,
    /// Asked when the server is turned on: it does not start without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<Exposure>,
    #[serde(default)]
    pub redaction: Redaction,
    /// How long a search shared from the app is answered, in minutes.
    #[serde(default = "share_minutes")]
    pub share_minutes: u32,
}

fn share_minutes() -> u32 {
    60
}

/// A day at most: a share is for a while, not a server left on.
pub const SHARE_MINUTES: std::ops::RangeInclusive<u32> = 1..=24 * 60;

impl Default for Mcp {
    fn default() -> Self {
        Self {
            v: VERSION,
            autostart: false,
            exposure: None,
            redaction: Redaction::default(),
            share_minutes: share_minutes(),
        }
    }
}

impl Mcp {
    pub fn check(&self) -> Result<()> {
        check_version(self.v)?;
        if let Some(exposure) = &self.exposure {
            exposure.check()?;
        }
        ensure!(
            !self.autostart || self.exposure.is_some(),
            "say which time the MCP server may show before it starts at login"
        );
        ensure!(
            SHARE_MINUTES.contains(&self.share_minutes),
            "a share lasts {} to {} minutes",
            SHARE_MINUTES.start(),
            SHARE_MINUTES.end()
        );
        self.redaction.check()
    }
}

/// Which sources a share lets be read: the text on the screens, and what
/// was said into the microphone or heard from the system's audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    pub screens: bool,
    pub microphone: bool,
    pub system_audio: bool,
}

/// The screens only: what is said is shared only when asked.
impl Default for Sources {
    fn default() -> Self {
        Self {
            screens: true,
            microphone: false,
            system_audio: false,
        }
    }
}

impl Sources {
    pub fn any(&self) -> bool {
        self.screens || self.microphone || self.system_audio
    }

    /// Whether what came from this screen or track may be read.
    pub fn allows(&self, source: &str) -> bool {
        match source {
            crate::speech::MICROPHONE => self.microphone,
            crate::speech::SYSTEM_AUDIO => self.system_audio,
            _ => self.screens,
        }
    }

    pub fn names(&self) -> Vec<&'static str> {
        [
            (self.screens, "screens"),
            (self.microphone, "microphone"),
            (self.system_audio, "system audio"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect()
    }
}

/// What the app shares from a search: only these periods, which are the
/// scenes found or the time chosen, and what they are, said to the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    /// From and to, in milliseconds since 1970; the end is not included.
    pub spans: Vec<(u64, u64)>,
    pub what: String,
    /// Without it, the screens only.
    #[serde(default)]
    pub sources: Sources,
    /// When the server stops by itself, written by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
}

/// More periods than scenes in a year of days.
pub const MAX_SPANS: usize = 100_000;

impl Share {
    /// Sorted, without empty periods, those that touch made one.
    pub fn new(mut spans: Vec<(u64, u64)>, what: String) -> Self {
        spans.retain(|(from, to)| from < to);
        spans.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
        for (from, to) in spans {
            match merged.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => merged.push((from, to)),
            }
        }
        Self {
            spans: merged,
            what,
            sources: Sources::default(),
            until_ms: None,
        }
    }

    pub fn check(&self) -> Result<()> {
        ensure!(!self.spans.is_empty(), "nothing to share");
        ensure!(self.sources.any(), "no source to share");
        ensure!(self.spans.len() <= MAX_SPANS, "too many periods");
        ensure!(
            self.spans.iter().all(|(from, to)| from < to)
                && self.spans.windows(2).all(|w| w[0].1 < w[1].0),
            "periods out of order"
        );
        Ok(())
    }

    /// The time from the first period to the end of the last.
    pub fn exposure(&self) -> Exposure {
        let from_ms = self.spans.first().map_or(0, |s| s.0);
        let to_ms = self.spans.last().map_or(0, |s| s.1);
        Exposure::Between { from_ms, to_ms }
    }
}

/// Where the server of an archive answers, and its process number: one
/// for each archive, in the user's runtime folder.
pub struct Paths {
    pub socket: std::path::PathBuf,
    pub pid: std::path::PathBuf,
    /// What it says while it runs: each tool called, without what it gave.
    pub log: std::path::PathBuf,
    /// What is shared, while a search shared from the app is answered.
    pub share: std::path::PathBuf,
}

impl Paths {
    pub fn of(store: &crate::store::Store) -> Result<Self> {
        use anyhow::Context;
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .context("XDG_RUNTIME_DIR is not set")?;
        let dir = std::path::PathBuf::from(runtime).join("wayrecall");
        let id = store.sealed_account()?.public.id().to_string();
        let name = format!("mcp-{}", &id[..id.len().min(16)]);
        Ok(Self {
            socket: dir.join(format!("{name}.sock")),
            pid: dir.join(format!("{name}.pid")),
            log: dir.join(format!("{name}.log")),
            share: dir.join(format!("{name}.share.json")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_checks() {
        let mcp = Mcp::default();
        assert!(!mcp.autostart && mcp.exposure.is_none());
        assert!(mcp.redaction.unusual && mcp.redaction.known);
        mcp.check().unwrap();
        // A file with only the version gets every default.
        let read: Mcp = serde_json::from_str(r#"{"v":1}"#).unwrap();
        assert_eq!(read, mcp);
        let mut started = mcp.clone();
        started.autostart = true;
        assert!(started.check().is_err());
        started.exposure = Some(Exposure::Recent { hours: 24 });
        started.check().unwrap();
        started.exposure = Some(Exposure::Between {
            from_ms: 5,
            to_ms: 5,
        });
        assert!(started.check().is_err());
        let mut odd = Mcp::default();
        odd.redaction.unusual_bits = 30.0;
        assert!(odd.check().is_err());
        assert_eq!(mcp.share_minutes, 60);
        let long = Mcp {
            share_minutes: 0,
            ..Mcp::default()
        };
        assert!(long.check().is_err());
    }

    #[test]
    fn shares() {
        let share = Share::new(vec![(50, 60), (10, 20), (15, 30), (40, 40)], "x".into());
        assert_eq!(share.spans, [(10, 30), (50, 60)]);
        share.check().unwrap();
        assert_eq!(
            share.exposure(),
            Exposure::Between {
                from_ms: 10,
                to_ms: 60
            }
        );
        assert!(Share::new(vec![(5, 5)], String::new()).check().is_err());
        let wrong = Share {
            spans: vec![(10, 20), (15, 30)],
            what: String::new(),
            sources: Sources::default(),
            until_ms: None,
        };
        assert!(wrong.check().is_err());
        let mut none = share.clone();
        none.sources.screens = false;
        assert!(none.check().is_err());
        let heard = Sources {
            screens: false,
            microphone: true,
            system_audio: false,
        };
        assert!(heard.allows("microphone") && !heard.allows("system audio"));
        assert!(!heard.allows("DP-1") && Sources::default().allows("DP-1"));
        // Written by an older app: the screens only.
        let old: Share = serde_json::from_str(r#"{"spans":[[1,2]],"what":"x"}"#).unwrap();
        assert_eq!(old.sources, Sources::default());
    }

    #[test]
    fn windows() {
        let hour = 3_600_000;
        assert_eq!(
            Exposure::Recent { hours: 2 }.window(10 * hour),
            (8 * hour, 10 * hour)
        );
        let between = Exposure::Between {
            from_ms: 1,
            to_ms: 100,
        };
        // Not into the future, which would be recorded later.
        assert_eq!(between.window(50), (1, 50));
        let json = serde_json::to_string(&Exposure::Recent { hours: 3 }).unwrap();
        assert_eq!(json, r#"{"kind":"recent","hours":3}"#);
    }
}
