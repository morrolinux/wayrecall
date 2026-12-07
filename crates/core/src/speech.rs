//! What was said on one audio track, as stored in a record.

use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};

use crate::{check_version, VERSION};

pub const MEDIA: &str = "application/x-wayrecall-speech";
/// The tracks, by the name the recorder gives them.
pub const MICROPHONE: &str = "microphone";
pub const SYSTEM_AUDIO: &str = "system audio";
const MAX_PLAIN: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Utterance {
    /// When it began, and for how long.
    pub unix_ms: u64,
    pub ms: u32,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Said {
    v: u32,
    said: Vec<Utterance>,
}

/// Compressed JSON, as for the text of a screen.
pub fn encode(said: Vec<Utterance>) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(&Said { v: VERSION, said })?;
    ensure!(json.len() <= MAX_PLAIN, "too much speech");
    Ok(miniz_oxide::deflate::compress_to_vec(&json, 6))
}

pub fn decode(data: &[u8]) -> Result<Vec<Utterance>> {
    let json = miniz_oxide::inflate::decompress_to_vec_with_limit(data, MAX_PLAIN)
        .map_err(|e| anyhow!("speech record: {e}"))?;
    let said: Said = serde_json::from_slice(&json)?;
    check_version(said.v)?;
    Ok(said.said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rubbish() {
        let said = vec![Utterance {
            unix_ms: 1_796_119_200_000,
            ms: 1500,
            text: "perch\u{e9} \"no\"".into(),
        }];
        let data = encode(said.clone()).unwrap();
        assert_eq!(decode(&data).unwrap(), said);
        assert!(decode(b"rubbish").is_err());
        // Right, except that it is too large.
        let mut large = br#"{"v":1,"said":[]}"#.to_vec();
        large.resize(MAX_PLAIN, b' ');
        assert!(decode(&miniz_oxide::deflate::compress_to_vec(&large, 9)).is_ok());
        large.push(b' ');
        let bomb = miniz_oxide::deflate::compress_to_vec(&large, 9);
        assert!(decode(&bomb).is_err());
    }
}
