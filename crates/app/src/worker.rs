//! Keys, decryption and decoding, away from the user interface. Dropping the
//! worker drops the keys.

use std::collections::VecDeque;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use eframe::egui;
use jiff::civil::Date;
use wayrecall_core::account::Account;
use wayrecall_core::pack::Level;
use wayrecall_core::store::{Found, Reader, Store};
use wayrecall_index::Index;
use wayrecall_view::{self as view, Catalog, Day, Filter, Match, Params, Scene, SceneHit};
use zeroize::Zeroizing;

use crate::frames::Frames;
use crate::times;

/// A picture: which one, and how large it has to be.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub pack: String,
    pub unix_ms: u64,
    pub screen: String,
    pub size: Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Size {
    /// One screen among others on a card.
    Tiny,
    Small,
    Large,
}

impl Size {
    /// Longest side.
    fn limit(self) -> u32 {
        match self {
            Self::Tiny => 256,
            Self::Small => 640,
            Self::Large => MAX_SIDE,
        }
    }
}

/// Pictures waiting: what was visible long ago is not wanted any more.
const MAX_WAITING: usize = 120;
/// No screen is larger: whatever is, is not decoded.
const MAX_SIDE: u32 = 16_384;
const MAX_ALLOC: u64 = 1 << 30;
/// Days searched, at most: scenes are cut again for each.
const MAX_DAYS: usize = 120;

pub enum Ask {
    Day(Date),
    Params(Params),
    Search(u64, String, Filter),
    Image(Key, Found),
    /// The whole picture, to the clipboard.
    Copy(Found),
    /// The picture as it was recorded, to a file chosen by the user, with
    /// this name suggested.
    Save(Found, String),
    Sound(u64, Found),
    Refresh,
}

pub enum Answer {
    Unlocked(Vec<Date>),
    Refused(String),
    Day(Date, Arc<Day>, Vec<Scene>),
    Image(Key, Option<egui::ColorImage>),
    Copied(egui::ColorImage),
    /// Saved, or not: what to say.
    Saved(String),
    /// A piece of sound at 48 kHz.
    Sound(u64, Vec<f32>),
    Results(u64, Result<Vec<(Date, SceneHit)>, String>),
    Indexed,
    Trouble(String),
}

#[derive(Default)]
struct Queue {
    asked: VecDeque<Ask>,
    stopping: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What was asked last for pictures, as that is what is visible now; but
    /// everything else before any picture.
    fn next(&self) -> Option<Ask> {
        let mut queue = self.lock();
        loop {
            if queue.stopping {
                return None;
            }
            let first = queue
                .asked
                .iter()
                .position(|a| !matches!(a, Ask::Image(..)));
            let ask = match first {
                Some(i) => queue.asked.remove(i),
                None => queue.asked.pop_back(),
            };
            if ask.is_some() {
                return ask;
            }
            queue = self.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub struct Worker {
    shared: Arc<Shared>,
    answers: mpsc::Receiver<Answer>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut queue = self.shared.lock();
        queue.stopping = true;
        queue.asked.clear();
        self.shared.wake.notify_all();
    }
}

#[derive(Clone)]
pub struct Out {
    tx: mpsc::Sender<Answer>,
    ctx: egui::Context,
}

impl Out {
    pub fn send(&self, answer: Answer) {
        let _ = self.tx.send(answer);
        self.ctx.request_repaint();
    }
}

impl Worker {
    pub fn start(
        store: Store,
        ctx: egui::Context,
        passphrase: Zeroizing<String>,
        params: Params,
    ) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        let (tx, answers) = mpsc::channel();
        let (out, mine) = (Out { tx, ctx }, shared.clone());
        std::thread::Builder::new()
            .name("archive".into())
            .spawn(move || {
                let opened = open(&store, &passphrase);
                drop(passphrase);
                match opened {
                    Ok((reader, search, since)) => {
                        work(&mine, &out, reader, search, since, params);
                    }
                    Err(e) => out.send(Answer::Refused(format!("{e:#}"))),
                }
            })?;
        Ok(Self { shared, answers })
    }

    /// A picture that is given up for this, if any.
    pub fn ask(&self, ask: Ask) -> Option<Key> {
        let mut queue = self.shared.lock();
        // Only the last search matters.
        if matches!(ask, Ask::Search(..)) {
            queue.asked.retain(|a| !matches!(a, Ask::Search(..)));
        }
        if matches!(ask, Ask::Params(_)) {
            queue.asked.retain(|a| !matches!(a, Ask::Params(_)));
        }
        queue.asked.push_back(ask);
        self.shared.wake.notify_one();
        let is_image = |a: &Ask| matches!(a, Ask::Image(..));
        if queue.asked.iter().filter(|a| is_image(a)).count() <= MAX_WAITING {
            return None;
        }
        let oldest = queue.asked.iter().position(is_image)?;
        match queue.asked.remove(oldest) {
            Some(Ask::Image(key, _)) => Some(key),
            _ => None,
        }
    }

    pub fn answers(&self) -> Vec<Answer> {
        self.answers.try_iter().collect()
    }
}

/// The index, with a reader of its own to bring it up to date.
struct Search {
    index: Index,
    reader: Reader,
}

fn open(store: &Store, passphrase: &str) -> Result<(Reader, Search, u64)> {
    let account: Account = store.sealed_account()?.unlock(passphrase)?;
    let reader = Reader::unlock(store, &account)?;
    let index = Index::open(&store.index_path(), &*account.index_key()?)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let since = store.retention()?.start(Level::Text, u64::try_from(now)?);
    let search = Search {
        index,
        reader: Reader::unlock(store, &account)?,
    };
    Ok((reader, search, since))
}

/// Newest first.
fn dates(reader: &Reader) -> Vec<Date> {
    let mut dates: Vec<Date> = reader
        .days(&Level::ALL)
        .iter()
        .flat_map(|d| times::dates(d))
        .collect();
    dates.sort_unstable();
    dates.dedup();
    dates.reverse();
    dates
}

fn work(
    shared: &Arc<Shared>,
    out: &Out,
    reader: Reader,
    search: Search,
    since: u64,
    mut params: Params,
) {
    out.send(Answer::Unlocked(dates(&reader)));
    let mut catalog = Catalog::new(reader);
    let mut frames = Frames::default();
    let index = searching(search, since, out.clone());
    while let Some(ask) = shared.next() {
        match ask {
            Ask::Day(date) => day(&mut catalog, date, &params, out),
            Ask::Params(new) => params = new,
            Ask::Refresh => {
                if let Err(e) = catalog.refresh() {
                    out.send(Answer::Trouble(format!("{e:#}")));
                }
                let _ = index.send(Query::Update);
                out.send(Answer::Unlocked(dates(catalog.reader())));
            }
            Ask::Search(id, words, filter) => {
                let (tx, rx) = mpsc::channel();
                if index.send(Query::Find(words, filter, tx)).is_err() {
                    continue;
                }
                let results = rx
                    .recv()
                    .context("the search ended")
                    .and_then(|m| m)
                    .map(|m| scenes(&mut catalog, &m, &params, out))
                    .map_err(|e| format!("{e:#}"));
                out.send(Answer::Results(id, results));
            }
            Ask::Image(key, found) => {
                let image = picture(catalog.reader(), &mut frames, &found, &key);
                if let Err(e) = &image {
                    out.send(Answer::Trouble(format!("picture: {e:#}")));
                }
                out.send(Answer::Image(key, image.ok()));
            }
            Ask::Copy(found) => match whole(catalog.reader(), &mut frames, &found) {
                Ok(image) => out.send(Answer::Copied(image)),
                Err(e) => out.send(Answer::Trouble(format!("copy: {e:#}"))),
            },
            Ask::Save(found, name) => match saved(catalog.reader(), &mut frames, &found) {
                // The dialog waits for the user: not here.
                Ok((data, kind)) => crate::save::ask(data, name, kind, out.clone()),
                Err(e) => out.send(Answer::Trouble(format!("save: {e:#}"))),
            },
            Ask::Sound(at, found) => {
                let sound = catalog
                    .reader()
                    .read(&found)
                    .and_then(|r| wayrecall_audio::decode(&r.data, wayrecall_audio::RATE));
                match sound {
                    Ok(samples) => out.send(Answer::Sound(at, samples)),
                    Err(e) => out.send(Answer::Trouble(format!("sound: {e:#}"))),
                }
            }
        }
    }
}

fn load(catalog: &mut Catalog, date: Date, out: &Out) -> Arc<Day> {
    let (from, to) = times::bounds(date);
    let (day, problems) = catalog.day(from, to);
    if let Some(problem) = problems.first() {
        out.send(Answer::Trouble(format!(
            "{date}: {} unreadable, such as: {}",
            problems.len(),
            problem.what
        )));
    }
    day
}

fn day(catalog: &mut Catalog, date: Date, params: &Params, out: &Out) {
    let day = load(catalog, date, out);
    let scenes = view::cut(&day, params);
    out.send(Answer::Day(date, day, scenes));
}

/// The scenes around what was found.
fn scenes(
    catalog: &mut Catalog,
    matches: &[Match],
    params: &Params,
    out: &Out,
) -> Vec<(Date, SceneHit)> {
    let known = dates(catalog.reader());
    let touched = known.into_iter().filter(|date| {
        let (from, to) = times::bounds(*date);
        matches.iter().any(|m| m.first < to && m.last >= from)
    });
    let mut all = Vec::new();
    for date in touched.take(MAX_DAYS) {
        let day = load(catalog, date, out);
        let cut = view::cut(&day, params);
        let (from, to) = times::bounds(date);
        let near: Vec<Match> = matches
            .iter()
            .filter(|m| m.first < to && m.last >= from)
            .cloned()
            .collect();
        all.extend(view::search(&near, &cut).into_iter().map(|h| (date, h)));
    }
    all.sort_by(|(_, a), (_, b)| {
        b.together
            .cmp(&a.together)
            .then(b.scene.start.cmp(&a.scene.start))
    });
    all
}

enum Query {
    Update,
    Find(String, Filter, mpsc::Sender<Result<Vec<Match>>>),
}

/// The index may take long to be brought up to date: pictures do not wait.
fn searching(mut search: Search, since: u64, out: Out) -> mpsc::Sender<Query> {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new().name("index".into());
    let _ = thread.spawn(move || {
        let update = |search: &mut Search| {
            let done = search
                .reader
                .refresh()
                .and_then(|()| search.index.expire(since))
                .and_then(|()| search.index.update(&search.reader, since));
            match done {
                Ok((_, problems)) if problems.is_empty() => {}
                Ok((_, problems)) => {
                    out.send(Answer::Trouble(format!(
                        "{} unreadable text packs",
                        problems.len()
                    )));
                }
                Err(e) => out.send(Answer::Trouble(format!("index: {e:#}"))),
            }
            out.send(Answer::Indexed);
        };
        update(&mut search);
        for query in rx {
            match query {
                Query::Update => update(&mut search),
                Query::Find(words, filter, reply) => {
                    let _ = reply.send(view::spans(&search.index, &words, &filter));
                }
            }
        }
    });
    tx
}

fn is_video(found: &Found) -> bool {
    found.info.media == view::video::MEDIA
}

/// Verified before it is decoded, and decoded within limits.
fn picture(
    reader: &Reader,
    frames: &mut Frames,
    found: &Found,
    key: &Key,
) -> Result<egui::ColorImage> {
    let limit = key.size.limit();
    if is_video(found) {
        return frames.image(reader, found, limit, key.size == Size::Large, from_video);
    }
    let record = reader.read(found)?;
    decode(&record.data, limit)
}

/// The whole picture.
fn whole(reader: &Reader, frames: &mut Frames, found: &Found) -> Result<egui::ColorImage> {
    if is_video(found) {
        return frames.image(reader, found, MAX_SIDE, true, from_video);
    }
    decode(&reader.read(found)?.data, MAX_SIDE)
}

/// As a file: a JPEG as it was recorded, a picture of a video as PNG.
fn saved(
    reader: &Reader,
    frames: &mut Frames,
    found: &Found,
) -> Result<(Zeroizing<Vec<u8>>, crate::save::Kind)> {
    if !is_video(found) {
        return Ok((reader.read(found)?.data, crate::save::Kind::Jpeg));
    }
    let image = whole(reader, frames, found)?;
    let rgb: Vec<u8> = image
        .pixels()
        .iter()
        .flat_map(|p| [p.r(), p.g(), p.b()])
        .collect();
    let mut png = Zeroizing::new(Vec::new());
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut *png),
        &rgb,
        image.resolution()[0] as u32,
        image.resolution()[1] as u32,
        image::ExtendedColorType::Rgb8,
    )?;
    Ok((png, crate::save::Kind::Png))
}

fn from_video(rgb: wayrecall_video::Rgb, limit: u32) -> Result<egui::ColorImage> {
    let image =
        image::RgbImage::from_raw(rgb.width, rgb.height, rgb.data).context("picture size")?;
    scaled(image, limit)
}

/// No side longer than the limit.
fn decode(data: &[u8], limit: u32) -> Result<egui::ColorImage> {
    let mut decoder =
        image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    decoder.limits(limits);
    scaled(decoder.decode()?.into_rgb8(), limit)
}

fn scaled(mut rgb: image::RgbImage, limit: u32) -> Result<egui::ColorImage> {
    let side = rgb.width().max(rgb.height());
    ensure!(side > 0, "empty picture");
    if side > limit {
        let scaled = |n: u32| (n * limit / side).max(1);
        rgb = image::imageops::thumbnail(&rgb, scaled(rgb.width()), scaled(rgb.height()));
    }
    let size = [rgb.width() as usize, rgb.height() as usize];
    Ok(egui::ColorImage::from_rgb(size, rgb.as_raw()))
}
