//! Keys, decryption and decoding, away from the user interface. Dropping the
//! worker drops the keys.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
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

use crate::frames::{self, Frames, How};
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

/// What a picture is for: how soon it is wanted, and so how it is decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Want {
    /// On a card at rest: seen now, alone.
    Rest,
    /// On a card just out of sight: seen soon, if nothing is seen now.
    Near,
    /// One of many moments of the same pack: moving over a card, or through
    /// a scene.
    Scrub,
}

/// Pictures waiting: what was visible long ago is not wanted any more.
const MAX_WAITING: usize = 120;
/// Pictures of cards out of sight, waiting.
const MAX_NEAR: usize = 200;
/// No screen is larger: whatever is, is not decoded.
const MAX_SIDE: u32 = 16_384;
const MAX_ALLOC: u64 = 1 << 30;
/// Days searched, at most: scenes are cut again for each.
const MAX_DAYS: usize = 120;

pub enum Ask {
    Day(Date),
    Params(Params),
    Search(u64, String, Filter),
    Image(Key, Found, Want),
    /// The whole picture, to the clipboard.
    Copy(Found),
    /// The picture as it was recorded, to a file chosen by the user, with
    /// this name suggested.
    Save(Found, String),
    Sound(u64, Found),
    Refresh,
    /// Back to this PC only.
    Leave(Arc<crate::transfer::Leaving>),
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

    fn next(&self) -> Option<Ask> {
        let mut queue = self.lock();
        loop {
            if queue.stopping {
                return None;
            }
            if let Some(ask) = queue.asked.pop_front() {
                return Some(ask);
            }
            queue = self.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct Job {
    key: Key,
    found: Found,
    want: Want,
}

/// A pack's screen decoded whole, at a size.
type Whole = (String, String, Size);

impl Job {
    /// What it waits for if that is being decoded.
    fn whole(&self) -> Option<Whole> {
        let k = &self.key;
        (self.want == Want::Scrub && k.size != Size::Large && is_video(&self.found))
            .then(|| (k.pack.clone(), k.screen.clone(), k.size))
    }

    fn how(&self) -> How {
        match (self.key.size, self.want) {
            (Size::Large, _) => How::Play,
            (_, Want::Scrub) => How::All,
            _ => How::One,
        }
    }
}

/// Pictures waiting, by how soon they are wanted.
#[derive(Default)]
struct Lanes {
    /// Large ones, for the first worker alone: its decoder follows the player.
    playing: VecDeque<Job>,
    /// Seen now: the last asked first.
    shown: VecDeque<Job>,
    /// Seen soon: the nearest, asked first, first.
    near: VecDeque<Job>,
    /// Being decoded whole.
    whole: HashSet<Whole>,
    /// Waiting for one of those, that will have decoded them too.
    parked: Vec<Job>,
    /// Counts the times the archive was read again.
    refreshed: u64,
    stopping: bool,
}

impl Lanes {
    /// The first worker plays, and leaves what is not seen to the others.
    fn take(&mut self, first: bool) -> Option<(Job, Option<Whole>)> {
        if first {
            if let Some(job) = self.playing.pop_back() {
                return Some((job, None));
            }
        }
        while let Some(job) = self.shown.pop_back() {
            let Some(whole) = job.whole() else {
                return Some((job, None));
            };
            if self.whole.contains(&whole) {
                self.parked.push(job);
                continue;
            }
            self.whole.insert(whole.clone());
            return Some((job, Some(whole)));
        }
        if first {
            return None;
        }
        self.near.pop_front().map(|job| (job, None))
    }

    /// Those that waited for it are found now.
    fn done(&mut self, whole: &Whole) {
        self.whole.remove(whole);
        let (ready, still) = std::mem::take(&mut self.parked)
            .into_iter()
            .partition(|j| j.whole().as_ref() == Some(whole));
        self.parked = still;
        self.shown.extend::<Vec<Job>>(ready);
    }
}

#[derive(Default)]
struct Pool {
    lanes: Mutex<Lanes>,
    wake: Condvar,
}

impl Pool {
    fn lock(&self) -> std::sync::MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A picture that is given up for this, if any.
    fn ask(&self, job: Job) -> Option<Key> {
        let mut lanes = self.lock();
        let (lane, most) = match (job.key.size, job.want) {
            (Size::Large, _) => (&mut lanes.playing, MAX_WAITING),
            (_, Want::Near) => (&mut lanes.near, MAX_NEAR),
            _ => (&mut lanes.shown, MAX_WAITING),
        };
        lane.push_back(job);
        let given_up = (lane.len() > most)
            .then(|| lane.pop_front())
            .flatten()
            .map(|j| j.key);
        self.wake.notify_all();
        given_up
    }
}

/// Workers for pictures: as many as there are cores to spare, up to a few.
fn painters() -> usize {
    std::thread::available_parallelism()
        .map_or(2, |n| n.get() / 2)
        .clamp(2, 4)
}

pub struct Worker {
    shared: Arc<Shared>,
    pool: Arc<Pool>,
    answers: mpsc::Receiver<Answer>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut queue = self.shared.lock();
        queue.stopping = true;
        queue.asked.clear();
        self.shared.wake.notify_all();
        drop(queue);
        let mut lanes = self.pool.lock();
        *lanes = Lanes {
            stopping: true,
            ..Lanes::default()
        };
        self.pool.wake.notify_all();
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
    pub fn start(store: Store, ctx: egui::Context, secret: Secret, params: Params) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        let pool = Arc::new(Pool::default());
        let (tx, answers) = mpsc::channel();
        let (out, mine, pictures) = (Out { tx, ctx }, shared.clone(), pool.clone());
        std::thread::Builder::new()
            .name("archive".into())
            .spawn(move || {
                let opened = open(&store, &secret, &out.ctx, painters());
                drop(secret);
                match opened {
                    Ok((account, reader, readers, search, since)) => {
                        let small = frames::Shared::default();
                        for (i, reader) in readers.into_iter().enumerate() {
                            let (pool, small, out) = (pictures.clone(), small.clone(), out.clone());
                            let _ = std::thread::Builder::new()
                                .name(format!("pictures {i}"))
                                .spawn(move || paint(i == 0, &pool, reader, small, &out));
                        }
                        let unlocked = Unlocked { store, account };
                        work(
                            &mine, &pictures, &out, &unlocked, reader, search, since, params,
                        );
                    }
                    Err(e) => out.send(Answer::Refused(format!("{e:#}"))),
                }
            })?;
        Ok(Self {
            shared,
            pool,
            answers,
        })
    }

    /// A picture that is given up for this, if any.
    pub fn ask(&self, ask: Ask) -> Option<Key> {
        if let Ask::Image(key, found, want) = ask {
            return self.pool.ask(Job { key, found, want });
        }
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
        None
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

/// A reader for the archive, one for each worker for pictures, and the index.
/// Kept while unlocked: the key to read of a bucket may be wanted later.
struct Unlocked {
    store: Store,
    account: Arc<Account>,
}

/// The bucket's keys, read with the account, then the work done aside.
fn leave(unlocked: &Unlocked, job: Arc<crate::transfer::Leaving>, out: &Out) {
    let built = (|| {
        let config = unlocked
            .store
            .storage()?
            .context("the archive is not sent to a bucket")?;
        Ok::<_, anyhow::Error>((
            wayrecall_storage::S3::reader(&config, &unlocked.account)?,
            wayrecall_storage::S3::writer(&config)?,
        ))
    })();
    let ctx = out.ctx.clone();
    match built {
        Ok((read, write)) => {
            let _ = std::thread::Builder::new()
                .name("leave".into())
                .spawn(move || job.run(&read, &write, &ctx));
        }
        Err(e) => out.send(Answer::Trouble(format!("{e:#}"))),
    }
}

/// What opens the account.
pub enum Secret {
    Passphrase(Zeroizing<String>),
    /// The PIN of a security key, which is then touched. `touching` is set
    /// while the key waits for it.
    Key {
        pin: Zeroizing<String>,
        touching: Arc<AtomicBool>,
    },
}

impl Secret {
    fn unlock(&self, store: &Store, ctx: &egui::Context) -> Result<Account> {
        let sealed = store.sealed_account()?;
        match self {
            Self::Passphrase(passphrase) => sealed.unlock(passphrase),
            Self::Key { pin, touching } => {
                let unlocked = wayrecall_fido::unlock(&sealed, pin, &mut || {
                    touching.store(true, Ordering::Relaxed);
                    ctx.request_repaint();
                });
                touching.store(false, Ordering::Relaxed);
                ctx.request_repaint();
                unlocked
            }
        }
    }
}

#[allow(clippy::type_complexity)]
fn open(
    store: &Store,
    secret: &Secret,
    ctx: &egui::Context,
    painters: usize,
) -> Result<(Arc<Account>, Reader, Vec<Reader>, Search, u64)> {
    let account: Arc<Account> = Arc::new(secret.unlock(store, ctx)?);
    // A bucket set while the app is open is read too.
    let reader = wayrecall_storage::following(store, account.clone())?;
    let readers = (0..painters)
        .map(|_| wayrecall_storage::following(store, account.clone()))
        .collect::<Result<_>>()?;
    let index = Index::open(&store.index_path(), &*account.index_key()?)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let since = store.retention()?.start(Level::Text, u64::try_from(now)?);
    let search = Search {
        index,
        reader: wayrecall_storage::following(store, account.clone())?,
    };
    Ok((account, reader, readers, search, since))
}

/// Newest first.
pub(crate) fn dates(reader: &Reader) -> Vec<Date> {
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

/// Pictures, one after the other, as soon as they are wanted.
fn paint(first: bool, pool: &Pool, mut reader: Reader, small: frames::Shared, out: &Out) {
    let mut frames = Frames::new(small);
    let mut refreshed = 0;
    loop {
        let (job, whole, now) = {
            let mut lanes = pool.lock();
            loop {
                if lanes.stopping {
                    return;
                }
                if let Some((job, whole)) = lanes.take(first) {
                    break (job, whole, lanes.refreshed);
                }
                lanes = pool.wake.wait(lanes).unwrap_or_else(|e| e.into_inner());
            }
        };
        // New packs are listed before pictures of them are asked for.
        if now != refreshed {
            refreshed = now;
            if let Err(e) = reader.refresh() {
                out.send(Answer::Trouble(format!("{e:#}")));
            }
        }
        let image = picture(&reader, &mut frames, &job.found, &job.key, job.how());
        if let Err(e) = &image {
            out.send(Answer::Trouble(format!("picture: {e:#}")));
        }
        out.send(Answer::Image(job.key, image.ok()));
        if let Some(whole) = whole {
            pool.lock().done(&whole);
            pool.wake.notify_all();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn work(
    shared: &Arc<Shared>,
    pool: &Pool,
    out: &Out,
    unlocked: &Unlocked,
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
                // The workers for pictures read it again before their next.
                pool.lock().refreshed += 1;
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
            // Handed to the workers for pictures by `ask`.
            Ask::Image(..) => {}
            Ask::Leave(job) => leave(unlocked, job, out),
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
pub(crate) fn picture(
    reader: &Reader,
    frames: &mut Frames,
    found: &Found,
    key: &Key,
    how: How,
) -> Result<egui::ColorImage> {
    let limit = key.size.limit();
    if is_video(found) {
        return frames.image(reader, found, limit, how, from_video);
    }
    let record = reader.read(found)?;
    decode(&record.data, limit)
}

/// The whole picture.
fn whole(reader: &Reader, frames: &mut Frames, found: &Found) -> Result<egui::ColorImage> {
    if is_video(found) {
        return frames.image(reader, found, MAX_SIDE, How::Play, from_video);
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
