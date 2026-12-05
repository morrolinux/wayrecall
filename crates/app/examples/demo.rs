//! An archive with made-up days, to try the app without real data: DIR.
//! Prints the passphrase.
//!
//! With --like-recorder, as the recorder keeps them: one screen, a picture
//! every 5 seconds, a reduced one at most every minute.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use anyhow::{Context, Result};
use image::{Rgb, RgbImage};
use wayrecall_core::event::{self, Event, Reason, Screen};
use wayrecall_core::pack::Level;
use wayrecall_core::record::Info;
use wayrecall_core::speech::{self, Utterance};
use wayrecall_core::store::{NewStore, Recorder};
use wayrecall_core::text::{self, Line};

const MIN: u64 = 60_000;
const SIZE: (u32, u32) = (1920, 1080);
const SCREENS: [(&str, [i32; 4]); 4] = [
    ("DP-1", [1920, 0, 1920, 1080]),
    ("DP-2", [0, 0, 1920, 1080]),
    ("DP-3", [2304, -1080, 1920, 1080]),
    ("DP-4", [3840, 0, 1920, 1080]),
];

/// Title, colour and words.
const TOPICS: [(&str, [u8; 3], &str); 5] = [
    ("Posta", [40, 60, 90], "fattura fornitore pagamento scadenza allegato ordine consegna preventivo importo cliente"),
    ("Editor", [30, 34, 30], "funzione compilatore errore modulo variabile ciclo riferimento prestito struttura libreria"),
    ("Mappe", [60, 80, 50], "itinerario montagna sentiero rifugio dislivello panorama partenza tappa stazione valico"),
    ("Ricette", [90, 50, 40], "farina lievito impasto forno pomodoro basilico mozzarella cottura temperatura teglia"),
    ("Bilancio", [50, 45, 80], "entrate uscite trimestre previsione margine imposte ricavi costo conto risparmio"),
];
/// On the screens nobody works on.
const ASIDE: [(&str, [u8; 3], &str); 4] = [
    ("Messaggi", [40, 40, 50], "ciao buongiorno arrivo stasera grazie perfetto domani scusa certo vediamo"),
    ("Musica", [60, 30, 60], "album brano artista playlist coda riproduzione volume genere classifica concerto"),
    ("Sistema", [25, 40, 40], "processore memoria disco rete ventola carico processi servizi batteria kernel"),
    ("Calendario", [50, 50, 30], "riunione appuntamento promemoria settimana dentista compleanno ferie luogo invito anniversario"),
];
const ENDINGS: [&str; 6] = ["", "etto", "issimo", "mente", "ando", "evole"];

struct Rng(u32);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as usize % n
    }
}

struct Demo<'a> {
    recorder: Recorder,
    /// Full pictures are video, as the recorder makes them: a stream per
    /// screen, started again in each pack.
    video: std::collections::HashMap<String, (wayrecall_video::Encoder, u64)>,
    font: FontRef<'a>,
    rng: Rng,
    clip: Vec<f32>,
    like_recorder: bool,
}

impl Demo<'_> {
    fn record(
        &mut self,
        level: Level,
        at: u64,
        media: &str,
        source: &str,
        data: &[u8],
    ) -> Result<()> {
        let info = Info {
            unix_ms: at,
            media: media.into(),
            source: source.into(),
            key: false,
        };
        self.recorder.record(level, info, data)
    }

    fn picture(&mut self, at: u64, name: &str, image: &RgbImage) -> Result<()> {
        let slot = wayrecall_core::time::slot(at, self.recorder.slot_ms());
        let start = self.video.get(name).is_none_or(|(_, s)| *s != slot);
        if start {
            let encoder = wayrecall_video::Encoder::new(
                image.width(),
                image.height(),
                wayrecall_video::Settings::default(),
            )?;
            self.video.insert(name.to_owned(), (encoder, slot));
        }
        let (encoder, _) = self.video.get_mut(name).context("no stream")?;
        let packet = encoder.encode_rgb(image.as_raw(), image.width(), image.height(), start)?;
        let info = Info {
            unix_ms: at,
            media: wayrecall_video::MEDIA.into(),
            source: name.into(),
            key: packet.key,
        };
        self.recorder.record(Level::Full, info, &packet.data)
    }

    fn event(&mut self, at: u64, event: Event) -> Result<()> {
        let data = event::encode(&event)?;
        self.record(Level::Text, at, event::MEDIA, event::SOURCE, &data)
    }

    fn draw(&self, image: &mut RgbImage, x: i32, y: i32, px: f32, text: &str) -> u32 {
        let font = self.font.as_scaled(PxScale::from(px));
        let mut pen = x as f32;
        for c in text.chars() {
            let id = font.glyph_id(c);
            let glyph =
                id.with_scale_and_position(px, ab_glyph::point(pen, y as f32 + font.ascent()));
            pen += font.h_advance(id);
            if let Some(outline) = self.font.outline_glyph(glyph) {
                let b = outline.px_bounds();
                outline.draw(|dx, dy, v| {
                    let (px, py) = (b.min.x as u32 + dx, b.min.y as u32 + dy);
                    if px < image.width() && py < image.height() && v > 0.3 {
                        image.put_pixel(px, py, Rgb([225, 225, 225]));
                    }
                });
            }
        }
        (pen - x as f32) as u32
    }

    /// A screen, and the text on it.
    fn screen(
        &mut self,
        at: u64,
        name: &str,
        (title, color, words): (&str, [u8; 3], &str),
        scroll: usize,
        full: bool,
        thin: bool,
    ) -> Result<()> {
        let words: Vec<String> = ENDINGS
            .iter()
            .flat_map(|e| words.split(' ').map(move |w| format!("{w}{e}")))
            .collect();
        let mut image = RgbImage::from_pixel(SIZE.0, SIZE.1, Rgb(color));
        let mut lines = Vec::new();
        let bar = "Attivita Finestre Impostazioni Rete".to_owned();
        for (i, line) in std::iter::once(bar)
            .chain(std::iter::once(format!("{title} {name}")))
            .chain((scroll..scroll + 22).map(|n| {
                (0..8)
                    .map(|k| words[(n * 7 + k * k * 3) % words.len()].as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            }))
            .enumerate()
        {
            let (y, px) = (20 + i as i32 * 43, if i == 1 { 40.0 } else { 26.0 });
            let width = self.draw(&mut image, 60, y, px, &line);
            lines.push(Line {
                place: [60, y as u32, width, px as u32],
                text: line,
            });
        }
        let jpeg = |image: &RgbImage, quality| -> Result<Vec<u8>> {
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
                .encode_image(image)?;
            Ok(out)
        };
        if full {
            self.picture(at, name, &image)?;
        }
        if thin {
            let small = image::imageops::thumbnail(&image, 1280, 720);
            self.record(Level::Thin, at, "image/jpeg", name, &jpeg(&small, 60)?)?;
        }
        let data = text::encode(lines)?;
        self.record(Level::Text, at, text::MEDIA, name, &data)
    }

    fn talk(&mut self, from: u64, minutes: u64) -> Result<()> {
        const SAID: [&str; 4] = [
            "I parigini hanno fama di essere egocentrici, scortesi e presuntuosi.",
            "Marco ha detto che la consegna slitta a gioved\u{ec}.",
            "Allora ci sentiamo domani mattina per il preventivo.",
            "S\u{ec}, per me va bene cos\u{ec}.",
        ];
        for i in 0..minutes * 4 {
            let at = from + i * 15_000;
            let track = if i % 2 == 0 {
                "microphone"
            } else {
                "system audio"
            };
            let mut writer = wayrecall_audio::Writer::new()?;
            writer.push(&self.clip)?;
            let file = writer.finish()?;
            self.record(Level::Audio, at, wayrecall_audio::MEDIA, track, &file)?;
            let data = speech::encode(vec![Utterance {
                unix_ms: at,
                ms: 6000,
                text: SAID[self.rng.below(SAID.len())].into(),
            }])?;
            self.record(Level::Text, at, speech::MEDIA, track, &data)?;
        }
        Ok(())
    }

    fn day(&mut self, start: u64, kind: usize) -> Result<()> {
        let screens = match self.like_recorder {
            true => &SCREENS[..1],
            false => &SCREENS[..],
        };
        self.event(start, Event::Started)?;
        self.event(
            start,
            Event::Screens(
                screens
                    .iter()
                    .map(|(name, place)| Screen {
                        name: (*name).into(),
                        place: *place,
                        pixels: [SIZE.0, SIZE.1],
                    })
                    .collect(),
            ),
        )?;
        let mut at = start + 1000;
        for part in 0..5 {
            let topic = (part + kind) % TOPICS.len();
            let main = screens[(part + kind) % screens.len()].0;
            let minutes = 6 + self.rng.below(12) as u64;
            for n in 0..minutes {
                // Kinds of days: all there, reduced only, text only.
                if self.like_recorder {
                    // Scrolling a line every 5 seconds.
                    for step in 0..12 {
                        let now = at + n * MIN + step * 5000;
                        let scroll = (n * 12 + step) as usize;
                        self.screen(now, main, TOPICS[topic], scroll, kind != 1, step == 0)?;
                    }
                    continue;
                }
                for (i, (name, _)) in screens.iter().enumerate() {
                    let now = at + n * MIN;
                    if *name == main {
                        self.screen(now, name, TOPICS[topic], n as usize, kind != 1, true)?;
                    } else if n % 5 == 0 {
                        self.screen(now + i as u64, name, ASIDE[i], 0, kind != 1, true)?;
                    }
                }
            }
            if part == 2 {
                self.talk(at + MIN, minutes - 2)?;
            }
            at += minutes * MIN;
            if part == 3 {
                self.event(at, Event::Paused(Reason::Locked))?;
                at += 20 * MIN;
                self.event(at - 1000, Event::Resumed)?;
            }
        }
        self.talk(at + 30 * MIN, 4)?;
        self.event(at + 35 * MIN, Event::Stopped)
    }
}

fn main() -> Result<()> {
    let dir = std::env::args().nth(1).context("DIR")?;
    let like_recorder = std::env::args().nth(2).as_deref() == Some("--like-recorder");
    let new = NewStore::create(Path::new(&dir))?;
    println!("{}", *new.credentials.passphrase);
    let store = new.commit()?;
    let (recorder, _) = Recorder::open(store)?;
    let mut demo = Demo {
        recorder,
        video: std::collections::HashMap::new(),
        font: FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT)?,
        rng: Rng(7),
        clip: wayrecall_audio::decode(
            include_bytes!("../../speech/tests/parigini.ogg"),
            wayrecall_audio::RATE,
        )?,
        like_recorder,
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    // Whole UTC days, at 8.
    let today = now / 86_400_000 * 86_400_000 + 8 * 60 * MIN;
    for (ago, kind) in [(40u64, 1), (8, 1), (2, 0), (1, 2)] {
        demo.day(today - ago * 86_400_000, kind)?;
    }
    demo.recorder.finish()
}
