//! One picture, piece of audio or text.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::Id;

pub const MAX_RECORD: usize = 64 * 1024 * 1024;

/// Where the record belongs is part of the encrypted content: a record moved
/// to another place is refused by the reader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub pack: Id,
    pub seq: u32,
    pub info: Info,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Info {
    pub unix_ms: u64,
    /// Media type, such as "image/jpeg".
    pub media: String,
    /// Screen or audio track.
    pub source: String,
    /// Video: decodable on its own. The other pictures of a screen need
    /// those before them in the same pack, back to the last key one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub key: bool,
}

fn is_false(b: &bool) -> bool {
    !b
}

#[derive(Debug)]
pub struct Record {
    pub info: Info,
    pub data: Zeroizing<Vec<u8>>,
}

pub(crate) fn encode(header: &Header, data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(data.len() <= MAX_RECORD, "record too large");
    let head = serde_json::to_vec(header)?;
    let mut out = Zeroizing::new(Vec::with_capacity(4 + head.len() + data.len()));
    out.extend_from_slice(&u32::try_from(head.len())?.to_le_bytes());
    out.extend_from_slice(&head);
    out.extend_from_slice(data);
    Ok(out)
}

pub(crate) fn decode(plain: &[u8]) -> Result<(Header, Record)> {
    let (len, rest) = plain.split_first_chunk::<4>().context("short record")?;
    let len = u32::from_le_bytes(*len) as usize;
    ensure!(len <= rest.len(), "short record");
    let (head, data) = rest.split_at(len);
    let header: Header = serde_json::from_slice(head).context("record header")?;
    let record = Record {
        info: header.info.clone(),
        data: Zeroizing::new(data.to_vec()),
    };
    Ok((header, record))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(key: bool) -> Header {
        Header {
            pack: Id([7; 16]),
            seq: 3,
            info: Info {
                unix_ms: 1_796_119_200_000,
                media: "video/av1".into(),
                source: "DP-1".into(),
                key,
            },
        }
    }

    #[test]
    fn key_round_trips_and_is_left_out_when_false() {
        for key in [false, true] {
            let plain = encode(&header(key), b"packet").unwrap();
            let (back, record) = decode(&plain).unwrap();
            assert_eq!(back, header(key));
            assert_eq!(&record.data[..], b"packet");
            let json = String::from_utf8_lossy(&plain);
            assert_eq!(json.contains("\"key\""), key, "{json}");
        }
    }

    #[test]
    fn records_from_before_video_still_read() {
        let head = br#"{"pack":"07070707070707070707070707070707","seq":3,"info":{"unix_ms":1,"media":"image/jpeg","source":"DP-1"}}"#;
        let mut plain = (head.len() as u32).to_le_bytes().to_vec();
        plain.extend_from_slice(head);
        plain.extend_from_slice(b"jpeg");
        let (header, _) = decode(&plain).unwrap();
        assert!(!header.info.key);
    }
}
