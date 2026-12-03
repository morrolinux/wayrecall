//! Full pictures as AV1: one stream per screen, started again at each pack, so
//! that every pack can be read, and deleted, on its own.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use wayrecall_core::time;
use wayrecall_video::{coded_size, Encoder, Packet, Settings, MIN_SIDE};

use crate::capture::pixels::RgbImage;

struct Stream {
    encoder: Encoder,
    /// Time slot of the pack its pictures go to.
    slot: u64,
}

pub struct Video {
    streams: HashMap<String, Stream>,
    slot_ms: u64,
    /// Screens already said to be stored as JPEG instead.
    warned: HashSet<String>,
}

impl Video {
    pub fn new(slot_ms: u64) -> Self {
        Self {
            streams: HashMap::new(),
            slot_ms,
            warned: HashSet::new(),
        }
    }

    /// Whether this picture would start a stream: then it is stored even if
    /// nothing changed, as the pack needs a key picture of the screen.
    pub fn starts(&self, output: &str, unix_ms: u64, image: &RgbImage) -> bool {
        self.streams.get(output).is_none_or(|s| {
            s.slot != time::slot(unix_ms, self.slot_ms)
                || s.encoder.size() != coded_size(image.width, image.height)
        })
    }

    /// None if the screen cannot be video, such as one too small: it is said
    /// once, and its pictures are stored as JPEG.
    pub fn encode(&mut self, output: &str, unix_ms: u64, image: &RgbImage) -> Option<Packet> {
        match self.try_encode(output, unix_ms, image) {
            Ok(packet) => {
                self.warned.remove(output);
                Some(packet)
            }
            Err(e) => {
                self.forget(output);
                if self.warned.insert(output.to_owned()) {
                    eprintln!("{output}: stored as JPEG, not video: {e:#}");
                }
                None
            }
        }
    }

    fn try_encode(&mut self, output: &str, unix_ms: u64, image: &RgbImage) -> Result<Packet> {
        anyhow::ensure!(
            image.width >= MIN_SIDE && image.height >= MIN_SIDE,
            "a {}x{} screen is too small",
            image.width,
            image.height
        );
        let start = self.starts(output, unix_ms, image);
        if start {
            // The old encoder goes first: only one of a screen at a time.
            self.streams.remove(output);
            let encoder = Encoder::new(image.width, image.height, Settings::default())?;
            self.streams.insert(
                output.to_owned(),
                Stream {
                    encoder,
                    slot: time::slot(unix_ms, self.slot_ms),
                },
            );
        }
        let stream = self.streams.get_mut(output).expect("stream just made");
        stream
            .encoder
            .encode_rgb(&image.data, image.width, image.height, start)
    }

    /// After a packet could not be stored: those after it would depend on
    /// it, so the next picture starts over.
    pub fn forget(&mut self, output: &str) {
        self.streams.remove(output);
    }

    /// Screens no longer captured free their encoders.
    pub fn keep_only(&mut self, outputs: &HashSet<&str>) {
        self.streams
            .retain(|name, _| outputs.contains(name.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOT: u64 = 300_000;
    /// The start of a slot.
    const T: u64 = 1_796_119_200_000;

    fn picture(width: u32, height: u32, shade: u8) -> RgbImage {
        RgbImage {
            data: vec![shade; (width * height * 3) as usize],
            width,
            height,
        }
    }

    #[test]
    fn keys_at_each_pack_and_size() {
        let mut video = Video::new(SLOT);
        let a = picture(128, 96, 40);
        let b = picture(128, 96, 200);
        assert!(video.starts("DP-1", T, &a));
        assert!(video.encode("DP-1", T, &a).unwrap().key);
        assert!(!video.starts("DP-1", T + 5_000, &b));
        assert!(!video.encode("DP-1", T + 5_000, &b).unwrap().key);
        // The next pack.
        assert!(video.starts("DP-1", T + SLOT, &b));
        assert!(video.encode("DP-1", T + SLOT, &b).unwrap().key);
        // Another size: a new stream.
        let c = picture(160, 96, 40);
        assert!(video.starts("DP-1", T + SLOT + 5_000, &c));
        assert!(video.encode("DP-1", T + SLOT + 5_000, &c).unwrap().key);
        // Screens have streams of their own.
        assert!(video.encode("DP-2", T + SLOT + 5_000, &a).unwrap().key);
        assert!(!video.encode("DP-1", T + SLOT + 10_000, &c).unwrap().key);
    }

    #[test]
    fn after_a_lost_packet_the_next_is_a_key() {
        let mut video = Video::new(SLOT);
        let a = picture(128, 96, 40);
        video.encode("DP-1", T, &a).unwrap();
        video.encode("DP-1", T + 5_000, &a).unwrap();
        video.forget("DP-1");
        assert!(video.starts("DP-1", T + 10_000, &a));
        assert!(video.encode("DP-1", T + 10_000, &a).unwrap().key);
    }

    #[test]
    fn tiny_screens_are_left_to_jpeg() {
        let mut video = Video::new(SLOT);
        assert!(video.encode("tiny", T, &picture(32, 32, 0)).is_none());
        assert!(video
            .encode("tiny", T + 5_000, &picture(32, 32, 0))
            .is_none());
    }

    #[test]
    fn screens_gone_free_their_encoder() {
        let mut video = Video::new(SLOT);
        let a = picture(128, 96, 40);
        video.encode("DP-1", T, &a).unwrap();
        video.encode("DP-2", T, &a).unwrap();
        video.keep_only(&["DP-2"].into_iter().collect());
        assert!(video.starts("DP-1", T + 5_000, &a));
        assert!(!video.starts("DP-2", T + 5_000, &a));
    }
}
