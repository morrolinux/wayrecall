//! The text read on one screen at one moment, as stored in a record.

use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};

use crate::{check_version, VERSION};

pub const MEDIA: &str = "application/x-wayrecall-text";
/// Far more than a screen can show: a larger one is not ours.
const MAX_PLAIN: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// Left, top, width and height in pixels of the full picture.
    pub place: [u32; 4],
    pub text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    v: u32,
    lines: Vec<Line>,
}

/// Compressed JSON. Its size tells how much text there was, as that of a
/// picture does.
pub fn encode(lines: Vec<Line>) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(&Page { v: VERSION, lines })?;
    ensure!(json.len() <= MAX_PLAIN, "too much text");
    Ok(miniz_oxide::deflate::compress_to_vec(&json, 6))
}

pub fn decode(data: &[u8]) -> Result<Vec<Line>> {
    let json = miniz_oxide::inflate::decompress_to_vec_with_limit(data, MAX_PLAIN)
        .map_err(|e| anyhow!("text record: {e}"))?;
    let page: Page = serde_json::from_slice(&json)?;
    check_version(page.v)?;
    Ok(page.lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rubbish() {
        let lines = vec![Line {
            place: [1, 2, 30, 4],
            text: "perch\u{e9} \"no\"".into(),
        }];
        let data = encode(lines.clone()).unwrap();
        assert_eq!(decode(&data).unwrap(), lines);
        assert!(decode(b"rubbish").is_err());
        // A bomb: nothing larger than the limit is unpacked.
        let bomb = miniz_oxide::deflate::compress_to_vec(&vec![b' '; MAX_PLAIN + 1], 9);
        assert!(bomb.len() < 100_000);
        assert!(decode(&bomb).is_err());
    }
}
