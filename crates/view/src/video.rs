//! Pictures stored as video: each depends on those before it in its pack,
//! back to the last key picture of its screen.

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use wayrecall_core::record::{Info, Record};
use wayrecall_video::{Decoder, Rgb};

pub use wayrecall_video::MEDIA;

/// Decodes the video records of a pack, in their order, handing over each
/// picture as it comes: one screen at a time is held, not all of them. With
/// a `limit`, pictures are made smaller by a whole factor so that no side is
/// longer (`u32::MAX`: as they are).
pub fn each_picture(records: &[Record], limit: u32, mut picture: impl FnMut(&Info, Result<Rgb>)) {
    // A decoder per screen, once it has seen a key picture.
    let mut decoders: HashMap<&str, Option<Decoder>> = HashMap::new();
    for record in records.iter().filter(|r| r.info.media == MEDIA) {
        let source = record.info.source.as_str();
        let slot = decoders.entry(source).or_default();
        if record.info.key {
            match slot {
                Some(decoder) => decoder.reset(),
                None => match Decoder::new() {
                    Ok(decoder) => *slot = Some(decoder),
                    Err(e) => {
                        picture(&record.info, Err(e));
                        continue;
                    }
                },
            }
        }
        let decoded = match slot {
            Some(decoder) => decoder.decode_within(&record.data, limit),
            None => Err(anyhow!("no key picture before it in its pack")),
        };
        if decoded.is_err() {
            // What follows depends on it: wait for the next key picture.
            *slot = None;
        }
        picture(&record.info, decoded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayrecall_video::{Encoder, Settings};
    use zeroize::Zeroizing;

    fn record(unix_ms: u64, source: &str, key: bool, data: Vec<u8>) -> Record {
        Record {
            info: Info {
                unix_ms,
                media: MEDIA.into(),
                source: source.into(),
                key,
            },
            data: Zeroizing::new(data),
        }
    }

    fn flat(shade: u8) -> Rgb {
        Rgb {
            data: vec![shade; 128 * 96 * 3],
            width: 128,
            height: 96,
        }
    }

    #[test]
    fn screens_are_decoded_apart_and_from_their_keys() {
        let mut a = Encoder::new(128, 96, Settings::default()).unwrap();
        let mut b = Encoder::new(128, 96, Settings::default()).unwrap();
        let mut records = Vec::new();
        for (i, shade) in [20u8, 120, 220].into_iter().enumerate() {
            let t = i as u64 * 5000;
            let p = a.encode(&flat(shade), false).unwrap();
            records.push(record(t, "A", p.key, p.data));
            let p = b.encode(&flat(255 - shade), false).unwrap();
            records.push(record(t, "B", p.key, p.data));
        }
        let mut got = Vec::new();
        each_picture(&records, u32::MAX, |info, rgb| {
            let rgb = rgb.unwrap();
            got.push((info.source.clone(), rgb.data[0]));
        });
        let shades: Vec<_> = got.iter().map(|(s, v)| (s.as_str(), *v)).collect();
        for (source, value) in shades {
            assert!(
                [20, 120, 220, 235, 135, 35]
                    .iter()
                    .any(|s: &u8| s.abs_diff(value) <= 3),
                "{source}: {value}"
            );
        }
        assert_eq!(got.len(), 6);

        // Without its key picture, a screen's pictures are refused.
        let mut errors = 0;
        each_picture(&records[2..], u32::MAX, |_, rgb| {
            errors += usize::from(rgb.is_err())
        });
        assert_eq!(errors, 4);
    }
}
