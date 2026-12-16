//! What the recorder was doing, so that a gap can be explained. Stored with
//! the text, which is kept longest.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{check_version, VERSION};

pub const MEDIA: &str = "application/x-wayrecall-event";
pub const SOURCE: &str = "recorder";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Event {
    /// Without a `Stopped` before the next one, it was interrupted.
    Started,
    Stopped,
    Paused(Reason),
    Resumed,
    /// The screens, from now on.
    Screens(Vec<Screen>),
    /// What was recorded between these times was deleted on purpose.
    Forgotten {
        from_ms: u64,
        to_ms: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    Locked,
    /// What waits to be sent to the bucket reached its limit.
    Buffer,
    /// Asked by the user.
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    pub name: String,
    /// Left, top, width and height within the desktop.
    pub place: [i32; 4],
    /// Width and height of its full pictures.
    pub pixels: [u32; 2],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Noted {
    v: u32,
    event: Event,
}

pub fn encode(event: &Event) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&Noted {
        v: VERSION,
        event: event.clone(),
    })?)
}

pub fn decode(data: &[u8]) -> Result<Event> {
    let noted: Noted = serde_json::from_slice(data).context("event record")?;
    check_version(noted.v)?;
    Ok(noted.event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rubbish() {
        for event in [
            Event::Started,
            Event::Paused(Reason::Locked),
            Event::Paused(Reason::Manual),
            Event::Forgotten {
                from_ms: 1,
                to_ms: 2,
            },
            Event::Screens(vec![Screen {
                name: "DP-1".into(),
                place: [-1920, 0, 1920, 1080],
                pixels: [1920, 1080],
            }]),
        ] {
            assert_eq!(decode(&encode(&event).unwrap()).unwrap(), event);
        }
        assert!(decode(b"rubbish").is_err());
        assert!(decode(br#"{"v":2,"event":"started"}"#).is_err());
    }
}
