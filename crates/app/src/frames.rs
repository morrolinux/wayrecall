//! Pictures stored as video, decoded from the key picture of their pack.
//!
//! Small ones (cards, the strip) come in crowds from the same packs: the first
//! asked of a screen and pack decodes them all, and keeps them reduced. A large
//! one is asked for picture after picture while playing: one decoder stays
//! where it was, and only goes back to a key picture when asked to go back.
//! Pictures are made RGB only when wanted, and at the size wanted or a little
//! larger: that, not decoding, is most of the time.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use eframe::egui;
use wayrecall_core::record::Record;
use wayrecall_core::store::{Found, Reader};
use wayrecall_core::Id;
use wayrecall_video::{Decoder, Rgb};
use wayrecall_view::video;

/// Packs read lately, decrypted: a few MB each.
const PACKS: usize = 6;
/// Reduced pictures kept here, in bytes of their pixels.
const SMALL_BYTES: usize = 300 << 20;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Picture {
    pack: Id,
    screen: String,
    unix_ms: u64,
    limit: u32,
}

/// One decoder, somewhere in the pictures of a screen in a pack.
struct Stream {
    pack: Id,
    screen: String,
    decoder: Decoder,
    /// Index, among the records of the pack, of the next to decode.
    next: usize,
}

#[derive(Default)]
pub struct Frames {
    packs: VecDeque<(Id, Arc<Vec<Record>>)>,
    stream: Option<Stream>,
    small: HashMap<Picture, egui::ColorImage>,
    order: VecDeque<Picture>,
    bytes: usize,
}

impl Frames {
    /// No side longer than `limit`.
    pub fn image(
        &mut self,
        reader: &Reader,
        found: &Found,
        limit: u32,
        large: bool,
        scale: impl Fn(Rgb, u32) -> Result<egui::ColorImage>,
    ) -> Result<egui::ColorImage> {
        let want = Picture {
            pack: found.entry.pack,
            screen: found.info.source.clone(),
            unix_ms: found.info.unix_ms,
            limit,
        };
        if let Some(image) = self.small.get(&want) {
            return Ok(image.clone());
        }
        let records = self.pack(reader, found)?;
        let at = records
            .iter()
            .position(|r| {
                r.info.media == video::MEDIA
                    && r.info.source == want.screen
                    && r.info.unix_ms == want.unix_ms
            })
            .context("the picture is not in its pack")?;
        if large {
            let rgb = self.stream_to(&records, at, &want)?;
            return scale(rgb, limit);
        }
        // All of this screen in the pack, reduced.
        let mine: Vec<Record> = records
            .iter()
            .filter(|r| r.info.media == video::MEDIA && r.info.source == want.screen)
            .map(|r| Record {
                info: r.info.clone(),
                data: r.data.clone(),
            })
            .collect();
        let mut failed = None;
        video::each_picture(&mine, limit, |info, rgb| {
            let image = rgb.and_then(|rgb| scale(rgb, limit));
            match image {
                Ok(image) => self.keep(
                    Picture {
                        unix_ms: info.unix_ms,
                        ..want.clone()
                    },
                    image,
                ),
                Err(e) if info.unix_ms == want.unix_ms => failed = Some(e),
                Err(_) => {}
            }
        });
        if let Some(e) = failed {
            return Err(e);
        }
        self.small
            .get(&want)
            .cloned()
            .ok_or_else(|| anyhow!("the picture could not be decoded"))
    }

    fn pack(&mut self, reader: &Reader, found: &Found) -> Result<Arc<Vec<Record>>> {
        let id = found.entry.pack;
        if let Some(i) = self.packs.iter().position(|(p, _)| *p == id) {
            let pack = self.packs.remove(i).expect("just found");
            let records = pack.1.clone();
            self.packs.push_back(pack);
            return Ok(records);
        }
        let records = Arc::new(reader.read_pack(&found.entry)?);
        self.packs.push_back((id, records.clone()));
        if self.packs.len() > PACKS {
            let (gone, _) = self.packs.pop_front().expect("more than none");
            if self.stream.as_ref().is_some_and(|s| s.pack == gone) {
                self.stream = None;
            }
        }
        Ok(records)
    }

    /// Decodes up to the record at `at`: from where the stream is, if it is
    /// before it with no key picture in between; else from the last key.
    fn stream_to(&mut self, records: &[Record], at: usize, want: &Picture) -> Result<Rgb> {
        let mine = |r: &Record| r.info.media == video::MEDIA && r.info.source == want.screen;
        let key = (0..=at)
            .rev()
            .find(|&i| mine(&records[i]) && records[i].info.key)
            .context("no key picture before it in its pack")?;
        let usable = self.stream.as_ref().is_some_and(|s| {
            s.pack == want.pack && s.screen == want.screen && s.next > key && s.next <= at
        });
        if !usable {
            let mut decoder = match self.stream.take() {
                Some(mut s) => {
                    s.decoder.reset();
                    s.decoder
                }
                None => Decoder::new()?,
            };
            decoder.reset();
            self.stream = Some(Stream {
                pack: want.pack,
                screen: want.screen.clone(),
                decoder,
                next: key,
            });
        }
        let stream = self.stream.as_mut().expect("set above");
        // Those before it only for what follows: not made RGB.
        let mut decoded = Ok(());
        for record in records[stream.next..at].iter().filter(|r| mine(r)) {
            decoded = stream.decoder.skip(&record.data);
            if decoded.is_err() {
                break;
            }
        }
        let rgb =
            decoded.and_then(|()| stream.decoder.decode_within(&records[at].data, want.limit));
        match rgb {
            Ok(rgb) => {
                stream.next = at + 1;
                Ok(rgb)
            }
            Err(e) => {
                self.stream = None;
                Err(e)
            }
        }
    }

    fn keep(&mut self, picture: Picture, image: egui::ColorImage) {
        if self.small.contains_key(&picture) {
            return;
        }
        self.bytes += image.pixels().len() * 4;
        self.order.push_back(picture.clone());
        self.small.insert(picture, image);
        while self.bytes > SMALL_BYTES {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(image) = self.small.remove(&old) {
                self.bytes -= image.pixels().len() * 4;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayrecall_core::pack::Level;
    use wayrecall_core::record::Info;
    use wayrecall_core::store::{NewStore, Recorder, Store};
    use wayrecall_video::{Encoder, Settings};

    /// The start of a slot, today-ish.
    const T: u64 = 1_796_119_200_000;

    fn flat(shade: u8) -> Rgb {
        Rgb {
            data: vec![shade; 128 * 96 * 3],
            width: 128,
            height: 96,
        }
    }

    fn to_image(rgb: Rgb, _limit: u32) -> Result<egui::ColorImage> {
        Ok(egui::ColorImage::from_rgb(
            [rgb.width as usize, rgb.height as usize],
            &rgb.data,
        ))
    }

    /// Two screens, six pictures each in one pack, a second key picture on A.
    fn archive(dir: &std::path::Path) -> (Reader, Vec<Found>) {
        let new = NewStore::create(dir).unwrap();
        let passphrase = new.credentials.passphrase.clone();
        let (mut recorder, _) = Recorder::open(new.commit().unwrap()).unwrap();
        let mut a = Encoder::new(128, 96, Settings::default()).unwrap();
        let mut b = Encoder::new(128, 96, Settings::default()).unwrap();
        for i in 0..6u64 {
            for (name, encoder, shade) in [
                ("A", &mut a, 20 + 40 * i as u8),
                ("B", &mut b, 230 - 40 * i as u8),
            ] {
                let packet = encoder.encode(&flat(shade), name == "A" && i == 3).unwrap();
                let info = Info {
                    unix_ms: T + i * 5000,
                    media: video::MEDIA.into(),
                    source: name.into(),
                    key: packet.key,
                };
                recorder.record(Level::Full, info, &packet.data).unwrap();
            }
        }
        recorder.finish().unwrap();
        let store = Store::open(dir).unwrap();
        let account = store.sealed_account().unwrap().unlock(&passphrase).unwrap();
        let reader = Reader::unlock(&store, &account).unwrap();
        let (found, problems) = reader.find(T, T + 60_000);
        assert!(problems.is_empty());
        (reader, found)
    }

    fn shade(image: &egui::ColorImage) -> u8 {
        image.pixels()[0].r()
    }

    #[test]
    fn pictures_in_any_order_are_right() {
        let dir = tempfile::tempdir().unwrap();
        let (reader, found) = archive(&dir.path().join("archive"));
        let of = |name: &str, i: u64| {
            found
                .iter()
                .find(|f| f.info.source == name && f.info.unix_ms == T + i * 5000)
                .unwrap()
        };
        let expected = |name: &str, i: u64| {
            if name == "A" {
                20 + 40 * i as u8
            } else {
                230 - 40 * i as u8
            }
        };
        let mut frames = Frames::default();
        // Playing, going back, to another screen and back, by key pictures.
        for (name, i, large) in [
            ("A", 0, true),
            ("A", 1, true),
            ("A", 2, true),
            ("A", 5, true),
            ("A", 1, true),
            ("B", 4, true),
            ("A", 4, true),
            ("B", 0, false),
            ("B", 5, false),
            ("A", 2, false),
        ] {
            let image = frames
                .image(&reader, of(name, i), 4096, large, to_image)
                .unwrap();
            let got = shade(&image);
            assert!(
                got.abs_diff(expected(name, i)) <= 4,
                "{name} {i}: {got}, not {}",
                expected(name, i)
            );
        }
    }
}
