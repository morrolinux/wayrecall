//! Pieces of recorded sound as Ogg Opus files: one channel, 48 kHz.
//!
//! Each piece is a file of its own, encoded from a fresh state, so that it can
//! be played without the others.

mod pieces;

use std::io::Cursor;

use anyhow::{ensure, Context, Result};
use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

pub use pieces::{Piece, Track, LONGEST_MS};

pub const MEDIA: &str = "audio/ogg";
pub const RATE: u32 = 48_000;
/// 20 ms.
const FRAME: usize = 960;
const BITS_PER_SECOND: i32 = 24_000;
/// The largest an Opus packet can be.
const MAX_PACKET: usize = 1275;
const SERIAL: u32 = 1;
/// Pages of one second: the overhead is negligible.
const FRAMES_PER_PAGE: usize = 50;

pub struct Writer {
    encoder: Encoder,
    packets: PacketWriter<'static, Vec<u8>>,
    /// Less than a frame, still to be encoded.
    rest: Vec<f32>,
    /// Encoded but not written yet: the last one is written differently.
    held: Option<Vec<u8>>,
    frames: u64,
    samples: u64,
    skip: u16,
}

impl Writer {
    pub fn new() -> Result<Self> {
        let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Audio)?;
        encoder.set_bitrate(Bitrate::Bits(BITS_PER_SECOND))?;
        let skip = u16::try_from(encoder.get_lookahead()?)?;
        let mut packets = PacketWriter::new(Vec::new());
        let mut head = b"OpusHead\x01\x01".to_vec();
        head.extend(skip.to_le_bytes());
        head.extend(RATE.to_le_bytes());
        // No gain, one or two channels.
        head.extend([0, 0, 0]);
        packets.write_packet(head, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        let vendor = b"wayrecall";
        let mut tags = b"OpusTags".to_vec();
        tags.extend(u32::try_from(vendor.len())?.to_le_bytes());
        tags.extend(vendor);
        tags.extend(0u32.to_le_bytes());
        packets.write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self {
            encoder,
            packets,
            rest: Vec::with_capacity(FRAME),
            held: None,
            frames: 0,
            samples: 0,
            skip,
        })
    }

    pub fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.samples += samples.len() as u64;
        self.feed(samples)
    }

    fn feed(&mut self, mut samples: &[f32]) -> Result<()> {
        while !samples.is_empty() {
            let (now, later) = samples.split_at(samples.len().min(FRAME - self.rest.len()));
            self.rest.extend_from_slice(now);
            samples = later;
            if self.rest.len() == FRAME {
                let packet = self.encoder.encode_vec_float(&self.rest, MAX_PACKET)?;
                self.rest.clear();
                if let Some(before) = self.held.replace(packet) {
                    self.frames += 1;
                    let end = if self.frames.is_multiple_of(FRAMES_PER_PAGE as u64) {
                        PacketWriteEndInfo::EndPage
                    } else {
                        PacketWriteEndInfo::NormalPacket
                    };
                    let at = self.frames * FRAME as u64;
                    self.packets.write_packet(before, SERIAL, end, at)?;
                }
            }
        }
        Ok(())
    }

    /// The whole file.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        // What the encoder delays must come out as well.
        let end = self.samples + u64::from(self.skip);
        let padding = (end.div_ceil(FRAME as u64) * FRAME as u64).max(FRAME as u64) - self.samples;
        self.feed(&vec![0.0; usize::try_from(padding)?])?;
        let last = self.held.take().context("no sound")?;
        // The true end: players cut the padding.
        self.packets
            .write_packet(last, SERIAL, PacketWriteEndInfo::EndStream, end)?;
        Ok(self.packets.into_inner())
    }
}

/// Decodes one of our pieces, at a rate Opus supports (such as 16000).
pub fn decode(file: &[u8], rate: u32) -> Result<Vec<f32>> {
    let mut packets = PacketReader::new(Cursor::new(file));
    let head = packets.read_packet()?.context("empty file")?.data;
    ensure!(
        head.len() == 19 && head.starts_with(b"OpusHead\x01\x01"),
        "not one of our sound files"
    );
    let skip = u64::from(u16::from_le_bytes([head[10], head[11]]));
    packets.read_packet()?.context("no tags")?;
    let mut decoder = Decoder::new(rate, Channels::Mono)?;
    let per = u64::from(RATE / rate);
    let mut samples = Vec::new();
    // The longest packet Opus allows: 120 ms.
    let mut frame = vec![0.0; rate as usize * 120 / 1000];
    let (mut end, mut complete) = (0, false);
    while let Some(packet) = packets.read_packet()? {
        let n = decoder.decode_float(&packet.data, &mut frame, false)?;
        samples.extend_from_slice(&frame[..n]);
        end = packet.absgp_page();
        complete = packet.last_in_stream();
    }
    ensure!(complete, "truncated sound file");
    samples.truncate(usize::try_from(end / per)?);
    let skip = usize::try_from(skip / per)?.min(samples.len());
    samples.drain(..skip);
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| 0.3 * (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin())
            .collect()
    }

    fn file(samples: &[f32]) -> Vec<u8> {
        let mut writer = Writer::new().unwrap();
        for part in samples.chunks(777) {
            writer.push(part).unwrap();
        }
        writer.finish().unwrap()
    }

    #[test]
    fn lengths_are_exact() {
        for n in [1, 959, 960, 961, 4800, 48_000, 100_001] {
            let data = file(&tone(n));
            assert_eq!(decode(&data, 48_000).unwrap().len(), n);
            assert!(decode(&data, 16_000).unwrap().len().abs_diff(n / 3) <= 1);
        }
    }

    #[test]
    fn the_sound_is_the_same() {
        let before = tone(48_000);
        let after = decode(&file(&before), 48_000).unwrap();
        // Aligned: the encoder's delay is gone.
        let error: f32 = before
            .iter()
            .zip(&after)
            .skip(4800)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            / 43_200.0;
        assert!(error.sqrt() < 0.05, "{}", error.sqrt());
    }

    #[test]
    fn bitrate() {
        // Noise does not compress.
        let mut x = 1u32;
        let noise: Vec<f32> = (0..RATE * 10)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 16) as f32 / 65_536.0 - 0.5
            })
            .collect();
        let bits = file(&noise).len() * 8 / 10;
        assert!((20_000..29_000).contains(&bits), "{bits} bit/s");
    }

    #[test]
    fn rubbish_is_refused() {
        assert!(decode(b"rubbish", 16_000).is_err());
        assert!(decode(&[], 16_000).is_err());
        let data = file(&tone(48_000));
        for cut in [10, 60, 100, data.len() / 2, data.len() - 1] {
            assert!(decode(&data[..cut], 16_000).is_err(), "{cut}");
        }
    }
}
