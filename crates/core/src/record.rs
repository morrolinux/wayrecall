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
