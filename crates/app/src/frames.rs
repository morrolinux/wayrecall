//! Pictures stored as video, decoded from the key picture of their pack.
//!
//! A large one is asked for picture after picture while playing: one decoder
//! stays where it was, and only goes back to a key picture when asked to go
//! back. A card at rest wants one picture of a pack, and soon: it is decoded
//! from the key picture up to it, the ones before not made RGB. Moving over a
//! card or through a scene asks for many of the same pack: the first decodes
//! them all, and keeps them reduced, for every worker to find.
//! Pictures are made RGB only when wanted, and at the size wanted or a little
//! larger: that, not decoding, is most of the time.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use eframe::egui;
use wayrecall_core::record::Record;
use wayrecall_core::store::{Found, Reader};
use wayrecall_core::Id;
use wayrecall_video::{Decoder, Rgb};
use wayrecall_view::video;

/// Packs read lately, decrypted: a few MB each.
const PACKS: usize = 6;
/// Reduced pictures kept, in bytes of their pixels.
const SMALL_BYTES: usize = 300 << 20;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Picture {
    pack: Id,
    screen: String,
    unix_ms: u64,
    limit: u32,
}

/// How a picture is decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// The next of those played: from where the player's decoder is.
    Play,
    /// Only it, soon.
    One,
    /// With all of its screen in its pack, kept reduced.
    All,
}

/// One decoder, somewhere in the pictures of a screen in a pack.
struct Stream {
    pack: Id,
    screen: String,
    decoder: Decoder,
    /// Index, among the records of the pack, of the next to decode.
    next: usize,
}

/// Where the time goes, all told.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Packs read and decrypted.
    pub packs: usize,
    pub reading: Duration,
    /// Pictures decoded, made RGB or not.
    pub decoded: usize,
    pub decoding: Duration,
}

/// Reduced pictures, the oldest forgotten first.
#[derive(Default)]
pub struct Small {
    images: HashMap<Picture, egui::ColorImage>,
    order: VecDeque<Picture>,
    bytes: usize,
}

impl Small {
    fn keep(&mut self, picture: Picture, image: egui::ColorImage) {
        if self.images.contains_key(&picture) {
            return;
        }
        self.bytes += image.pixels().len() * 4;
        self.order.push_back(picture.clone());
        self.images.insert(picture, image);
        while self.bytes > SMALL_BYTES {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(image) = self.images.remove(&old) {
                self.bytes -= image.pixels().len() * 4;
            }
        }
    }
}

/// The reduced pictures of all the workers.
pub type Shared = Arc<Mutex<Small>>;

fn lock(small: &Shared) -> std::sync::MutexGuard<'_, Small> {
    small.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
pub struct Frames {
    pub stats: Stats,
    packs: VecDeque<(Id, Arc<Vec<Record>>)>,
    /// The player's.
    playing: Option<Stream>,
    /// For a picture alone.
    one: Option<Stream>,
    small: Shared,
}

impl Frames {
    pub fn new(small: Shared) -> Self {
        Self {
            small,
            ..Self::default()
        }
    }

    /// No side longer than `limit`.
    pub fn image(
        &mut self,
        reader: &Reader,
        found: &Found,
        limit: u32,
        how: How,
        scale: impl Fn(Rgb, u32) -> Result<egui::ColorImage>,
    ) -> Result<egui::ColorImage> {
        let want = Picture {
            pack: found.entry.pack,
            screen: found.info.source.clone(),
            unix_ms: found.info.unix_ms,
            limit,
        };
        if let Some(image) = lock(&self.small).images.get(&want) {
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
        let started = Instant::now();
        if how != How::All {
            let slot = match how {
                How::Play => &mut self.playing,
                _ => &mut self.one,
            };
            let rgb = stream_to(slot, &mut self.stats, &records, at, &want);
            self.stats.decoding += started.elapsed();
            let image = scale(rgb?, limit)?;
            if how == How::One {
                lock(&self.small).keep(want, image.clone());
            }
            return Ok(image);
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
        let mut wanted = None;
        let mut decoded = 0;
        video::each_picture(&mine, limit, |info, rgb| {
            decoded += 1;
            let image = rgb.and_then(|rgb| scale(rgb, limit));
            if info.unix_ms == want.unix_ms {
                wanted = Some(
                    image
                        .as_ref()
                        .map(|i| i.clone())
                        .map_err(|e| anyhow!("{e:#}")),
                );
            }
            if let Ok(image) = image {
                let picture = Picture {
                    unix_ms: info.unix_ms,
                    ..want.clone()
                };
                lock(&self.small).keep(picture, image);
            }
        });
        self.stats.decoded += decoded;
        self.stats.decoding += started.elapsed();
        wanted.unwrap_or_else(|| Err(anyhow!("the picture could not be decoded")))
    }

    fn pack(&mut self, reader: &Reader, found: &Found) -> Result<Arc<Vec<Record>>> {
        let id = found.entry.pack;
        if let Some(i) = self.packs.iter().position(|(p, _)| *p == id) {
            let pack = self.packs.remove(i).expect("just found");
            let records = pack.1.clone();
            self.packs.push_back(pack);
            return Ok(records);
        }
        let started = Instant::now();
        let records = Arc::new(reader.read_pack(&found.entry)?);
        self.stats.packs += 1;
        self.stats.reading += started.elapsed();
        self.packs.push_back((id, records.clone()));
        if self.packs.len() > PACKS {
            let (gone, _) = self.packs.pop_front().expect("more than none");
            for slot in [&mut self.playing, &mut self.one] {
                if slot.as_ref().is_some_and(|s| s.pack == gone) {
                    *slot = None;
                }
            }
        }
        Ok(records)
    }
}

/// Decodes up to the record at `at`: from where the stream is, if it is
/// before it with no key picture in between; else from the last key.
fn stream_to(
    slot: &mut Option<Stream>,
    stats: &mut Stats,
    records: &[Record],
    at: usize,
    want: &Picture,
) -> Result<Rgb> {
    let mine = |r: &Record| r.info.media == video::MEDIA && r.info.source == want.screen;
    let key = (0..=at)
        .rev()
        .find(|&i| mine(&records[i]) && records[i].info.key)
        .context("no key picture before it in its pack")?;
    let usable = slot.as_ref().is_some_and(|s| {
        s.pack == want.pack && s.screen == want.screen && s.next > key && s.next <= at
    });
    if !usable {
        let mut decoder = match slot.take() {
            Some(s) => s.decoder,
            None => Decoder::new()?,
        };
        decoder.reset();
        *slot = Some(Stream {
            pack: want.pack,
            screen: want.screen.clone(),
            decoder,
            next: key,
        });
    }
    let stream = slot.as_mut().expect("set above");
    // Those before it only for what follows: not made RGB.
    let mut decoded = Ok(());
    for record in records[stream.next..at].iter().filter(|r| mine(r)) {
        stats.decoded += 1;
        decoded = stream.decoder.skip(&record.data);
        if decoded.is_err() {
            break;
        }
    }
    stats.decoded += 1;
    let rgb = decoded.and_then(|()| stream.decoder.decode_within(&records[at].data, want.limit));
    match rgb {
        Ok(rgb) => {
            stream.next = at + 1;
            Ok(rgb)
        }
        Err(e) => {
            *slot = None;
            Err(e)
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
        for small in [How::All, How::One] {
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
                ("A", 5, false),
                ("B", 3, false),
            ] {
                let how = if large { How::Play } else { small };
                let image = frames
                    .image(&reader, of(name, i), 4096, how, to_image)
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
}
