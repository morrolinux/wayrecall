//! The window: locked, or showing scenes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Rect, RichText, TextureHandle, TextureOptions, Ui};
use jiff::civil::Date;
use wayrecall_core::store::{Found, Store};
use wayrecall_view::{Day, Filter, Params, Scene, SceneHit, Shot};
use zeroize::{Zeroize, Zeroizing};

use crate::player::Player;
use crate::prefs::Prefs;
use crate::scene::View;
use crate::settings::{later, take, Pending, Probed};
use crate::times;
use crate::worker::{Answer, Ask, Key, Secret, Size, Want, Worker};

pub const ACCENT: Color32 = Color32::from_rgb(255, 170, 60);
/// Textures kept: some hundred megabytes at most.
fn kept(size: Size) -> usize {
    match size {
        Size::Tiny => 1000,
        Size::Small => 200,
        Size::Large => 16,
    }
}

const TROUBLES: usize = 3;
/// How long what was just done is said.
const NOTICE: Duration = Duration::from_secs(6);
/// How often the size of the archive is looked at again.
const MEASURE: Duration = Duration::from_secs(10 * 60);
/// The next search: zero is none.
static SEARCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Loaded {
    pub day: Arc<Day>,
    pub scenes: Vec<Scene>,
}

/// Decoded pictures; `None` if it could not be read.
#[derive(Default)]
pub struct Pictures {
    /// With when it was last used.
    ready: HashMap<Key, (Option<TextureHandle>, u64)>,
    clock: u64,
    asked: HashMap<Key, Want>,
}

impl Pictures {
    /// Asks for it if it is not there, or asks again if it was asked for as
    /// seen later and is wanted now.
    pub fn get(
        &mut self,
        worker: &Worker,
        shot: &Shot,
        size: Size,
        want: Want,
    ) -> Option<TextureHandle> {
        let key = key(&shot.found, size);
        if let Some((texture, used)) = self.ready.get_mut(&key) {
            self.clock += 1;
            *used = self.clock;
            return texture.clone();
        }
        let sooner = match self.asked.get(&key) {
            None => true,
            Some(Want::Near) => want != Want::Near,
            Some(_) => false,
        };
        if sooner {
            self.asked.insert(key.clone(), want);
            if let Some(given_up) = worker.ask(Ask::Image(key, shot.found.clone(), want)) {
                self.asked.remove(&given_up);
            }
        }
        None
    }

    /// If it is there, without asking for it.
    pub fn ready(&mut self, shot: &Shot, size: Size) -> Option<TextureHandle> {
        let (texture, used) = self.ready.get_mut(&key(&shot.found, size))?;
        self.clock += 1;
        *used = self.clock;
        texture.clone()
    }

    fn put(&mut self, ctx: &egui::Context, key: Key, image: Option<egui::ColorImage>) {
        self.asked.remove(&key);
        let texture = image.map(|image| ctx.load_texture("picture", image, TextureOptions::LINEAR));
        self.clock += 1;
        let size = key.size;
        self.ready.insert(key, (texture, self.clock));
        let of_size = || self.ready.iter().filter(|(k, _)| k.size == size);
        if of_size().count() > kept(size) {
            let oldest = of_size()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.ready.remove(&oldest);
            }
        }
    }
}

pub(crate) fn key(found: &Found, size: Size) -> Key {
    Key {
        pack: found.entry.pack.to_string(),
        unix_ms: found.info.unix_ms,
        screen: found.info.source.clone(),
        size,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Range {
    All,
    /// Up to now, moving with it a minute at a time.
    Minutes(u64),
    Days(i64),
    Custom,
}

/// Which end of the period the calendar sets.
#[derive(Clone, Copy, PartialEq)]
pub enum Edge {
    From,
    To,
}

pub struct SearchState {
    pub words: String,
    pub range: Range,
    pub from: String,
    pub to: String,
    /// Times of those days: without them, the days are whole.
    pub from_time: String,
    pub to_time: String,
    /// Only this time, from and to, instead of the range: a scene.
    pub within: Option<(u64, u64)>,
    /// What was last asked for.
    sent: Option<(String, Filter)>,
    id: u64,
    pub waiting: bool,
    pub results: Option<Result<Vec<(Date, SceneHit)>, String>>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            words: String::new(),
            range: Range::All,
            from: String::new(),
            to: String::new(),
            from_time: String::new(),
            to_time: String::new(),
            within: None,
            sent: None,
            id: 0,
            waiting: false,
            results: None,
        }
    }
}

impl SearchState {
    /// Searches only within this time.
    pub fn within(from: u64, to: u64, words: &str) -> Self {
        Self {
            words: words.to_owned(),
            within: Some((from, to)),
            ..Self::default()
        }
    }

    /// Asks again if what is wanted has changed.
    fn ask(&mut self, worker: &Worker) {
        let words = self.words.trim().to_owned();
        if words.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            self.results = None;
            self.waiting = false;
            self.sent = None;
            return;
        }
        let now = (words, self.filter());
        if self.sent.as_ref() != Some(&now) {
            // One count for all searches: the answers are told apart by it.
            self.id = SEARCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.waiting = true;
            worker.ask(Ask::Search(self.id, now.0.clone(), now.1.clone()));
            self.sent = Some(now);
        }
    }

    /// To be asked again.
    fn stale(&mut self) {
        self.sent = None;
        self.waiting = false;
    }

    /// The days asked for, from and to, either open; none for any time.
    pub fn days(&self) -> Option<(Option<Date>, Option<Date>)> {
        let days = match self.range {
            Range::All => return None,
            Range::Minutes(_) => (
                Some(times::local(self.filter().from).date()),
                Some(times::today()),
            ),
            Range::Days(n) => {
                let today = times::today();
                (
                    today.checked_sub(jiff::Span::new().days(n - 1)).ok(),
                    Some(today),
                )
            }
            Range::Custom => (self.from.trim().parse().ok(), self.to.trim().parse().ok()),
        };
        (days != (None, None)).then_some(days)
    }

    fn filter(&self) -> Filter {
        if let Some((from, to)) = self.within {
            return Filter { from, to };
        }
        let start = |date: Date| times::bounds(date).0;
        let (from, to) = match self.range {
            Range::All => (0, 0),
            Range::Minutes(n) => {
                // Asked again once a minute, not at each frame.
                let minute = times::now_ms() / 60_000;
                (minute.saturating_sub(n) * 60_000, 0)
            }
            Range::Days(n) => {
                let first = times::today().checked_sub(jiff::Span::new().days(n - 1));
                (first.map_or(0, start), 0)
            }
            Range::Custom => (
                self.from.trim().parse().map_or(0, |d| {
                    times::typed(&self.from_time).map_or(start(d), |t| times::at(d, t))
                }),
                // Up to the end of the day, or of the minute.
                self.to.trim().parse().map_or(0, |d| {
                    times::typed(&self.to_time)
                        .map_or(times::bounds(d).1, |t| times::at(d, t) + 60_000)
                }),
            ),
        };
        Filter { from, to }
    }

    /// Whether a scene is in the time asked for: whole days need no check.
    pub fn keeps(&self, scene: &Scene) -> bool {
        match self.range {
            Range::Minutes(_) | Range::Custom => {
                let Filter { from, to } = self.filter();
                scene.end > from && (to == 0 || scene.start < to)
            }
            _ => true,
        }
    }

    /// Whether words are searched for: else, only the time narrows.
    fn has_words(&self) -> bool {
        self.words.chars().filter(|c| c.is_alphanumeric()).count() >= 2
    }

    /// What MCP clients would read of what the search shows now: the scenes
    /// found, or else the time asked for.
    pub fn share(&self) -> Result<wayrecall_core::mcp::Share, String> {
        let now = times::now_ms();
        let filter = self.filter();
        let (from, to) = match filter.to {
            0 => (filter.from, now),
            to => (filter.from, to.min(now)),
        };
        // The end is not included: up to the minute before it.
        let when = format!("{} – {}", moment(from), moment(to.saturating_sub(1)));
        let (spans, what) = if self.has_words() {
            let found = match &self.results {
                _ if self.waiting => return Err("Still searching…".into()),
                Some(Ok(found)) if !found.is_empty() => found,
                Some(Ok(_)) => return Err("Nothing found: nothing to share.".into()),
                Some(Err(why)) => return Err(why.clone()),
                None => return Err("Still searching…".into()),
            };
            let spans: Vec<(u64, u64)> = found
                .iter()
                .map(|(_, hit)| (hit.scene.start.max(from), hit.scene.end.min(to)))
                .collect();
            let words: String = self.words.trim().chars().take(60).collect();
            let scenes = match found.len() {
                1 => "1 scene".to_owned(),
                n => format!("{n} scenes"),
            };
            let when = match self.range {
                Range::All => String::new(),
                _ => format!(", {when}"),
            };
            (spans, format!("{scenes} with “{words}”{when}"))
        } else {
            if self.days().is_none() {
                return Err("Search for words, or choose when, first: all that \
                            was recorded is not shared."
                    .into());
            }
            (vec![(from, to)], format!("all that was recorded {when}"))
        };
        let share = wayrecall_core::mcp::Share::new(spans, what);
        share
            .check()
            .map_err(|_| "Nothing recorded in this time: nothing to share.".to_owned())?;
        Ok(share)
    }
}

/// A moment, as the cards show it: the day, unless today.
fn moment(unix_ms: u64) -> String {
    let at = times::local(unix_ms);
    match at.date() == times::today() {
        true => at.strftime("%H:%M").to_string(),
        false => at.strftime("%-d %b %Y %H:%M").to_string(),
    }
}

/// Everything that exists only while unlocked.
pub struct Open {
    /// Only for what needs no key: the size of the packs.
    store: Store,
    pub worker: Worker,
    pub dates: Vec<Date>,
    pub days: HashMap<Date, Loaded>,
    pub asked: HashSet<Date>,
    pub pictures: Pictures,
    pub search: SearchState,
    pub view: Option<View>,
    pub player: Player,
    pub params: Params,
    pub prefs: Prefs,
    pub tuning: bool,
    pub indexing: bool,
    /// Scroll to this day.
    pub jump: Option<Date>,
    /// Scroll to this height of all the days.
    pub scroll_to: Option<f32>,
    /// Where the days are, and what of them is seen.
    pub rail: crate::home::Rail,
    /// What the archive takes, and when it was last looked at.
    pub size: Option<u64>,
    /// What the packs of each day take.
    pub day_sizes: std::collections::BTreeMap<Date, u64>,
    measuring: Option<Pending<(u64, std::collections::BTreeMap<Date, u64>)>>,
    measured: Option<Instant>,
    /// What was just done, and when.
    notice: Option<(String, Instant)>,
    /// The options of the search are open.
    options: bool,
    /// The calendar of the options: which day it sets, and the month shown.
    calendar: Option<(Edge, Date)>,
    troubles: VecDeque<String>,
    sharing: crate::share::Sharing,
}

impl Open {
    /// The days recorded, the newest first: those asked for, if the search
    /// says which.
    pub fn shown_dates(&self) -> Vec<Date> {
        let Some((from, to)) = self.search.days() else {
            return self.dates.clone();
        };
        self.dates
            .iter()
            .filter(|d| from.is_none_or(|f| **d >= f) && to.is_none_or(|t| **d <= t))
            .copied()
            .collect()
    }

    /// From when to when, how many scenes were found, and what it takes.
    fn summary(&self) -> Option<String> {
        let dates = self.shown_dates();
        let filtered = self.search.days().is_some();
        let mut parts = Vec::new();
        if let Some(Ok(found)) = &self.search.results {
            parts.push(match found.len() {
                1 => "1 scene".to_owned(),
                n => format!("{n} scenes"),
            });
        }
        let day = |d: &Date| d.strftime("%-d %B %Y").to_string();
        match (dates.last(), dates.first()) {
            (Some(first), Some(last)) if first == last => parts.push(day(first)),
            (Some(first), Some(last)) => parts.push(format!("{} – {}", day(first), day(last))),
            _ if filtered => parts.push("Nothing recorded in these days".to_owned()),
            _ => return None,
        }
        let size = match filtered {
            // The packs of the days shown.
            true => {
                let (from, to) = (dates.last()?, dates.first()?);
                let sum: u64 = self.day_sizes.range(*from..=*to).map(|(_, n)| n).sum();
                (!self.day_sizes.is_empty()).then_some(sum)
            }
            // All of the archive.
            false => self.size,
        };
        if let Some(size) = size {
            parts.push(crate::estimate::size(size as f64));
        }
        Some(parts.join("   ·   "))
    }

    pub fn want_day(&mut self, date: Date) {
        if !self.days.contains_key(&date) && self.asked.insert(date) {
            self.worker.ask(Ask::Day(date));
        }
    }

    /// Screens seen so far.
    fn screens(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .days
            .values()
            .flat_map(|d| &d.scenes)
            .flat_map(|s| &s.screens)
            .cloned()
            .collect();
        all.sort();
        all.dedup();
        all
    }

    fn recut(&mut self) {
        self.worker.ask(Ask::Params(self.params.clone()));
        // Those shown are cut again here, at once.
        for loaded in self.days.values_mut() {
            loaded.scenes = wayrecall_view::cut(&loaded.day, &self.params);
        }
        self.search.sent = None;
    }

    /// The search of the scene, or else of all of them.
    pub fn searching(&mut self) -> &mut SearchState {
        match &mut self.view {
            Some(view) => &mut view.search,
            None => &mut self.search,
        }
    }

    fn search_if_changed(&mut self) {
        if self.view.is_some() && self.search.waiting {
            // The worker keeps the last search only: this one, again later.
            self.search.stale();
        }
        let worker = &self.worker;
        match &mut self.view {
            Some(view) => view.search.ask(worker),
            None => self.search.ask(worker),
        }
    }

    fn take(&mut self, ctx: &egui::Context) -> Option<String> {
        for answer in self.worker.answers() {
            match answer {
                Answer::Unlocked(dates) => self.dates = dates,
                Answer::Refused(why) => return Some(why),
                Answer::Day(date, day, scenes) => {
                    self.asked.remove(&date);
                    // Recorded in a UTC day that only touches this one.
                    if scenes.is_empty() {
                        self.dates.retain(|d| *d != date);
                    }
                    self.days.insert(date, Loaded { day, scenes });
                }
                Answer::Image(key, image) => self.pictures.put(ctx, key, image),
                Answer::Copied(image) => {
                    ctx.copy_image(image);
                    self.notice = Some(("Copied".to_owned(), Instant::now()));
                }
                Answer::Saved(said) => self.notice = Some((said, Instant::now())),
                Answer::Sound(id, samples) => self.player.add(id, samples),
                Answer::Results(id, results) if id == self.search.id => {
                    self.search.waiting = false;
                    if let Ok(found) = &results {
                        let dates: HashSet<Date> = found.iter().map(|(d, _)| *d).collect();
                        for date in dates {
                            self.want_day(date);
                        }
                    }
                    self.search.results = Some(results);
                }
                Answer::Results(id, results) => {
                    if let Some(view) = self.view.as_mut().filter(|v| v.search.id == id) {
                        view.search.waiting = false;
                        view.search.results = Some(results);
                    }
                }
                Answer::Indexed => {
                    self.indexing = false;
                    self.search.stale();
                    if let Some(view) = &mut self.view {
                        view.search.stale();
                    }
                }
                Answer::Trouble(what) => {
                    if !self.troubles.contains(&what) {
                        self.troubles.push_back(what);
                    }
                    if self.troubles.len() > TROUBLES {
                        self.troubles.pop_front();
                    }
                }
            }
        }
        None
    }

    /// Looks at the size of the archive, if not just done.
    fn measure(&mut self, ctx: &egui::Context, archive: &std::path::Path) {
        if let Some((size, days)) = take(&self.measuring) {
            self.size = Some(size);
            self.day_sizes = days;
            self.measuring = None;
        }
        let due = self.measured.is_none_or(|at| at.elapsed() >= MEASURE);
        if due && self.measuring.is_none() {
            let archive = archive.to_owned();
            let store = self.store.clone();
            self.measuring = Some(later(ctx, move || {
                let days = crate::estimate::by_day(&store, &archive);
                (crate::estimate::in_all(&store, &archive), days)
            }));
            self.measured = Some(Instant::now());
        }
    }

    fn refresh(&mut self) {
        self.measured = None;
        self.worker.ask(Ask::Refresh);
        self.indexing = true;
        // Only the last days can have grown.
        if let Some(last) = self.dates.first().copied() {
            let yesterday = last.yesterday().unwrap_or(last);
            for date in [last, yesterday, times::today()] {
                self.days.remove(&date);
                self.asked.remove(&date);
            }
        }
    }
}

pub struct App {
    store: Store,
    lock_after: Duration,
    used: Instant,
    typed: Zeroizing<String>,
    refused: Option<String>,
    unlocking: bool,
    /// A security key opens the archive, and is used instead of the
    /// passphrase.
    has_keys: bool,
    with_key: bool,
    /// Set while the security key waits to be touched.
    touching: Arc<AtomicBool>,
    open: Option<Box<Open>>,
    /// Told apart from the summary of the same name: kept while locked.
    params: Params,
    archive: std::path::PathBuf,
    /// Open also while locked: they are not encrypted.
    settings: Option<crate::settings::Panel>,
    /// The screens connected now, as the recorder finds them.
    probing: Option<Pending<Vec<Probed>>>,
    monitors: Vec<(String, String)>,
    /// The archive coming back from the bucket.
    leaving: Option<Arc<crate::transfer::Leaving>>,
    /// How it went, and when.
    left: Option<(Result<String, String>, Instant)>,
    /// Closing was asked for while the archive came back: done after.
    close_when_back: bool,
    sending: crate::transfer::Sending,
    /// The service started again, if bringing the archive back was cut short.
    resuming: Option<Pending<Option<Result<String, String>>>>,
}

/// How long how bringing the archive back went is said.
const LEFT: Duration = Duration::from_secs(60);

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        store: Store,
        archive: std::path::PathBuf,
        lock_after: Duration,
    ) -> Self {
        cc.egui_ctx.set_visuals(visuals());
        let resuming = {
            let archive = archive.clone();
            Some(later(&cc.egui_ctx, move || {
                crate::transfer::resume(&archive)
            }))
        };
        // Who added a key wants it first.
        let keys = has_keys(&store);
        Self {
            store,
            lock_after,
            used: Instant::now(),
            typed: Zeroizing::new(String::new()),
            refused: None,
            unlocking: false,
            has_keys: keys,
            with_key: keys,
            touching: Arc::default(),
            open: None,
            params: Params::default(),
            archive,
            settings: None,
            probing: Some(later(&cc.egui_ctx, crate::settings::probe)),
            monitors: Vec::new(),
            leaving: None,
            left: None,
            close_when_back: false,
            sending: crate::transfer::Sending::default(),
            resuming,
        }
    }

    /// How things are shown: those of the open archive, or else as saved.
    fn prefs(&self) -> Prefs {
        match &self.open {
            Some(open) => open.prefs.clone(),
            None => {
                let mut prefs = Prefs::load();
                prefs.learn(&self.monitors);
                prefs
            }
        }
    }

    fn open_settings(&mut self, ctx: &egui::Context) {
        let (store, archive) = (self.store.clone(), self.archive.clone());
        let seen = self.open.as_ref().map(|o| o.screens()).unwrap_or_default();
        let prefs = self.prefs();
        self.settings = Some(crate::settings::Panel::new(
            ctx, store, archive, seen, prefs,
        ));
    }

    fn settings_button(&mut self, ui: &mut Ui) {
        let on = self.settings.is_some();
        let clicked =
            crate::chrome::icon_button(ui, "Settings", on, crate::settings::gear).clicked();
        if clicked && !on {
            self.open_settings(&ui.ctx().clone());
        }
    }

    fn lock(&mut self, ctx: &egui::Context) {
        if let Some(open) = self.open.take() {
            self.params = open.params.clone();
        }
        self.unlocking = false;
        self.typed.zeroize();
        self.has_keys = has_keys(&self.store);
        // A wrong PIN or passphrase keeps the choice.
        self.with_key &= self.has_keys;
        forget(ctx);
    }

    fn unlock(&mut self, ctx: &egui::Context) {
        let typed = std::mem::replace(&mut self.typed, Zeroizing::new(String::new()));
        let secret = if self.with_key {
            self.touching.store(false, Ordering::Relaxed);
            Secret::Key {
                pin: Zeroizing::new(typed.trim_end_matches(['\r', '\n']).to_owned()),
                touching: self.touching.clone(),
            }
        } else {
            // Pasted ones often come with a line break.
            Secret::Passphrase(Zeroizing::new(typed.trim().to_owned()))
        };
        forget(ctx);
        self.refused = None;
        let started = Worker::start(self.store.clone(), ctx.clone(), secret, self.params.clone());
        match started {
            Ok(worker) => {
                self.unlocking = true;
                let mut prefs = Prefs::load();
                if prefs.learn(&self.monitors) {
                    prefs.save();
                }
                self.open = Some(Box::new(Open {
                    worker,
                    dates: Vec::new(),
                    days: HashMap::new(),
                    asked: HashSet::new(),
                    pictures: Pictures::default(),
                    search: SearchState::default(),
                    view: None,
                    player: Player::new(),
                    params: self.params.clone(),
                    prefs,
                    tuning: false,
                    indexing: true,
                    jump: None,
                    scroll_to: None,
                    rail: Default::default(),
                    size: None,
                    day_sizes: Default::default(),
                    store: self.store.clone(),
                    measuring: None,
                    measured: None,
                    notice: None,
                    options: false,
                    calendar: None,
                    troubles: VecDeque::new(),
                    sharing: Default::default(),
                }));
            }
            Err(e) => self.refused = Some(format!("{e:#}")),
        }
    }

    fn locked(&mut self, ui: &mut Ui) {
        egui::Panel::top("bar")
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(6.0);
                let row =
                    Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 26.0));
                crate::chrome::drag_area(ui, ui.max_rect());
                ui.allocate_rect(row, egui::Sense::hover());
                let mut right = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(row)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                );
                crate::chrome::window_buttons(&mut right);
                ui.add_space(4.0);
            });
        egui::Panel::bottom("below")
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| self.settings_button(ui));
                ui.add_space(6.0);
            });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.35);
                ui.heading("Wayrecall");
                ui.add_space(12.0);
                if self.unlocking {
                    ui.spinner();
                    if self.touching.load(Ordering::Relaxed) {
                        ui.add_space(8.0);
                        ui.label("Touch the security key");
                    }
                    return;
                }
                let hint = if self.with_key {
                    "PIN of the security key"
                } else {
                    "Passphrase"
                };
                let field = ui.add(
                    egui::TextEdit::singleline(&mut *self.typed)
                        .id_salt(self.with_key)
                        .password(true)
                        .hint_text(hint)
                        .desired_width(380.0),
                );
                // Nothing else here takes the keyboard, unless the settings
                // are open over it: what is typed there is not a passphrase.
                let free = self.settings.is_none();
                let entered = free && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if free {
                    field.request_focus();
                }
                ui.add_space(8.0);
                if (ui.button("Unlock").clicked() || entered) && !self.typed.is_empty() {
                    let ctx = ui.ctx().clone();
                    self.unlock(&ctx);
                }
                if self.has_keys {
                    ui.add_space(8.0);
                    let other = if self.with_key {
                        "Use the passphrase"
                    } else {
                        "Use a security key"
                    };
                    if ui.link(other).clicked() {
                        self.with_key = !self.with_key;
                        self.typed.zeroize();
                        self.refused = None;
                    }
                }
                if let Some(why) = &self.refused {
                    ui.add_space(8.0);
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
            });
        });
    }
}

/// Whether a security key opens the archive; read while locked, as keys may
/// be added meanwhile.
pub(crate) fn has_keys(store: &Store) -> bool {
    store
        .sealed_account()
        .is_ok_and(|sealed| !sealed.keys().is_empty())
}

/// Text fields remember what was typed, to undo it.
fn forget(ctx: &egui::Context) {
    ctx.memory_mut(|m| *m = egui::Memory::default());
    ctx.set_visuals(visuals());
}

/// Dark, with a hand over what can be clicked.
fn visuals() -> egui::Visuals {
    egui::Visuals {
        interact_cursor: Some(egui::CursorIcon::PointingHand),
        ..egui::Visuals::dark()
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| !i.events.is_empty()) {
            self.used = Instant::now();
        }
        if self.leaving.is_some() {
            // Not locked meanwhile, nor closed: the recorder is stopped.
            self.used = Instant::now();
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_when_back = true;
            }
        }
        if let Some(resumed) = take(&self.resuming) {
            self.resuming = None;
            if let Some(said) = resumed {
                self.left = Some((said, Instant::now()));
            }
        }
        if let Some(done) = self.leaving.as_ref().and_then(|l| l.finished()) {
            self.leaving = None;
            // Closed as asked, unless something went wrong: then it is said.
            if std::mem::take(&mut self.close_when_back) && done.is_ok() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            self.left = Some((done, Instant::now()));
            if let Some(open) = &mut self.open {
                open.refresh();
            }
            if let Some(panel) = &mut self.settings {
                panel.left(&ctx);
            }
        }
        if let Some(open) = &mut self.open {
            if open.player.playing() {
                self.used = Instant::now();
            }
            if let Some(why) = open.take(&ctx) {
                self.refused = Some(why);
                self.lock(&ctx);
            } else if !open.dates.is_empty() || !open.indexing {
                self.unlocking = false;
            }
        }
        if self.open.is_some() && self.used.elapsed() >= self.lock_after {
            self.lock(&ctx);
        }
        if let Some(probed) = take(&self.probing) {
            self.probing = None;
            self.monitors = Probed::named(&probed);
            if let Some(open) = &mut self.open {
                if open.prefs.learn(&self.monitors) {
                    open.prefs.save();
                }
            }
        }
        if let Some(open) = &mut self.open {
            open.measure(&ctx, &self.archive);
            self.sending.look(&ctx, &self.store, &self.archive);
        }
        self.shown(ui);
        if let Some(panel) = &mut self.settings {
            panel.set_app(self.open.is_some(), self.leaving.is_some());
            let open = panel.show(&ctx);
            if panel.take_keys_changed() {
                self.has_keys = has_keys(&self.store);
                self.with_key = self.has_keys;
            }
            if let Some(job) = panel.take_leave() {
                if let Some(o) = &self.open {
                    let job = Arc::new(job);
                    o.worker.ask(Ask::Leave(job.clone()));
                    self.leaving = Some(job);
                    self.left = None;
                }
            }
            // Changed there, and saved: shown so here at once.
            if let Some(o) = &mut self.open {
                let p = panel.prefs();
                o.prefs.monitors = p.monitors.clone();
                o.prefs.monitor_names = p.monitor_names;
                o.prefs.hours = p.hours;
                o.prefs.time_zoom = p.time_zoom;
                o.prefs.time_pan = p.time_pan;
                o.prefs.time_jog = p.time_jog;
            }
            if !open {
                self.settings = None;
            }
        }
        crate::chrome::edges(ui);
    }
}

impl App {
    fn shown(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let settings = self.settings.is_some();
        let Some(open) = self.open.as_mut().filter(|_| !self.unlocking) else {
            self.locked(ui);
            return;
        };
        ctx.request_repaint_after(Duration::from_secs(5));
        let (leaving, left, sending) = (self.leaving.clone(), &self.left, &mut self.sending);
        let closing = self.close_when_back;
        let transfer = |ui: &mut Ui, width: f32| {
            if let Some(leaving) = &leaving {
                leaving.show(ui, width);
                if closing {
                    ui.vertical_centered(|ui| {
                        ui.label("The app closes once the archive is back here.")
                    });
                }
            } else {
                sending.show(ui, width);
            }
            if let Some((said, when)) = left.as_ref().filter(|(_, w)| w.elapsed() < LEFT) {
                ui.add_space(2.0);
                ui.vertical_centered(|ui| {
                    ui.set_max_width(width * 1.5);
                    match said {
                        Ok(text) => ui.label(text),
                        Err(text) => ui.colored_label(ui.visuals().error_fg_color, text),
                    };
                });
                ui.ctx().request_repaint_after(LEFT - when.elapsed());
            }
        };
        let pressed = bar(open, ui, settings, &self.archive, transfer);
        if pressed.lock {
            self.lock(&ctx);
            return;
        }
        if pressed.settings && !settings {
            self.open_settings(&ctx);
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        open.search_if_changed();
        if open.view.is_some() {
            crate::scene::show(open, ui);
        } else {
            crate::home::show(open, ui);
        }
    }
}

/// What was pressed in the bar.
struct Pressed {
    lock: bool,
    settings: bool,
}

/// Search and filters.
/// `transfer` shows what moves to or from the bucket, at a width.
fn bar(
    open: &mut Open,
    ui: &mut Ui,
    settings: bool,
    archive: &std::path::Path,
    transfer: impl FnOnce(&mut Ui, f32),
) -> Pressed {
    let mut lock = false;
    let mut gear = false;
    egui::Panel::top("bar").show(ui, |ui| {
        ui.add_space(6.0);
        let row = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 26.0));
        crate::chrome::drag_area(ui, ui.max_rect());
        ui.allocate_rect(row, egui::Sense::hover());
        let part =
            |ui: &mut Ui, layout| ui.new_child(egui::UiBuilder::new().max_rect(row).layout(layout));
        let center = egui::Layout::left_to_right(egui::Align::Center);

        let mut left = part(ui, center);
        if open.view.is_some() && icon(&mut left, "⬅", "Back to all scenes (Esc)").clicked() {
            close(open);
        }

        let mut right = part(ui, egui::Layout::right_to_left(egui::Align::Center));
        crate::chrome::window_buttons(&mut right);
        right.add_space(10.0);
        lock =
            crate::chrome::icon_button(&mut right, "Lock", false, crate::chrome::padlock).clicked();
        gear = crate::chrome::icon_button(&mut right, "Settings", settings, crate::settings::gear)
            .clicked();
        if icon(&mut right, "🔄", "Look for what is new").clicked() {
            open.refresh();
        }
        let tuning = icon(&mut right, "✂", "How scenes are cut");
        if tuning.clicked() {
            open.tuning = !open.tuning;
        }
        if open.tuning {
            tuning.highlight();
        }
        // In a scene each screen is shown, or hidden, from its lane.
        if open.view.is_none() {
            thumbnails(open, &mut right);
        }
        if open.searching().waiting || open.indexing {
            right.spinner();
            if open.indexing {
                right.weak("indexing");
            }
        }

        let width = (row.width() * 0.4).clamp(160.0, 420.0);
        let field = Rect::from_center_size(row.center(), egui::vec2(width, row.height()));
        let mut middle = part(ui, center);
        middle.set_clip_rect(field.intersect(ui.clip_rect()));
        let toggle = search_field(open, &mut middle, field);
        if open.view.is_none() {
            options(open, ui, field, toggle.as_ref());
            let place = Rect::from_min_size(
                field.right_top() + egui::vec2(10.0, 0.0),
                egui::vec2(80.0, field.height()),
            );
            let (store, archive) = (open.store.clone(), archive.to_owned());
            let search = &open.search;
            let indexing = open.indexing;
            open.sharing
                .show(ui, place, field, &store, &archive, || match indexing {
                    true => Err("Still indexing: share once it is done.".into()),
                    false => search.share(),
                });
        }

        let field_width = field.width();
        if open.view.is_none() {
            if let Some(said) = open.summary() {
                ui.add_space(4.0);
                ui.vertical_centered(|ui| {
                    ui.weak(said).on_hover_text(
                        "The days recorded and what they take, on this PC and in the \
                         bucket: all of them, or those the search asks for",
                    )
                });
            }
        }
        transfer(ui, field_width);
        if open.tuning {
            tune(open, ui);
        }
        for trouble in &open.troubles {
            ui.colored_label(ui.visuals().warn_fg_color, trouble);
        }
        if let Some((said, when)) = &open.notice {
            if when.elapsed() < NOTICE {
                ui.weak(said);
                ui.ctx().request_repaint_after(NOTICE);
            }
        }
        ui.add_space(4.0);
    });
    Pressed {
        lock,
        settings: gear,
    }
}

/// A button with only an icon.
fn icon(ui: &mut Ui, glyph: &str, what: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(glyph).size(16.0)).min_size(egui::vec2(28.0, 24.0)))
        .on_hover_text(what)
}

/// What to search for, with a cross that clears it.
/// The button of the options, if there is one.
fn search_field(open: &mut Open, ui: &mut Ui, rect: Rect) -> Option<egui::Response> {
    let in_scene = open.view.is_some();
    // Over all scenes, the options too, at the end of the field.
    let end = if in_scene {
        rect.right()
    } else {
        rect.right() - 26.0
    };
    let hint = if in_scene {
        "Search this scene"
    } else {
        "Search all scenes"
    };
    let words = &mut open.searching().words;
    let find = ui.put(
        rect,
        egui::TextEdit::singleline(words)
            .hint_text(hint)
            .margin(egui::Margin {
                left: 6,
                right: (rect.right() - end) as i8 + 26,
                top: 4,
                bottom: 4,
            }),
    );
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::F)) {
        find.request_focus();
    }
    if !words.is_empty() {
        let cross = Rect::from_center_size(
            egui::pos2(end - 13.0, rect.center().y),
            egui::vec2(20.0, 20.0),
        );
        let clear = ui
            .put(cross, egui::Button::new("🗙").frame(false))
            .on_hover_text("Clear");
        // Over the field, which would show where text goes.
        if ui.rect_contains_pointer(cross) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if clear.clicked() {
            words.clear();
            find.request_focus();
        }
    }
    // Above the field, which would take its clicks.
    let mut toggle = None;
    if !in_scene {
        let place = Rect::from_center_size(
            egui::pos2(rect.right() - 14.0, rect.center().y),
            egui::vec2(24.0, 22.0),
        );
        let filtered = open.search.range != Range::All;
        let response = ui
            .put(place, egui::Button::new("").frame(false))
            .on_hover_text(match filtered {
                true => format!("Search options: {}", range_name(open.search.range)),
                false => "Search options".to_owned(),
            });
        let ink = if filtered || open.options {
            ACCENT
        } else {
            ui.visuals().widgets.style(&response).fg_stroke.color
        };
        if ui.rect_contains_pointer(place) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let square = Rect::from_center_size(place.center(), egui::vec2(13.0, 12.0));
        crate::chrome::sliders(ui.painter(), square, ink);
        if response.clicked() {
            open.options = !open.options;
        }
        toggle = Some(response);
    }
    // Escape leaves the field only, not the scene.
    if find.lost_focus() {
        ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    }
    // In a scene, Enter goes to where the words are.
    if in_scene && find.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        let back = ui.input(|i| i.modifiers.shift);
        crate::scene::next_found(open, back);
        find.request_focus();
    }
    toggle
}

pub fn close(open: &mut Open) {
    open.player.pause();
    open.view = None;
}

fn range_name(range: Range) -> &'static str {
    match range {
        Range::All => "Any time",
        Range::Minutes(60) => "Last hour",
        Range::Minutes(_) => "Last 30 minutes",
        Range::Days(1) => "Today",
        Range::Days(7) => "Last 7 days",
        Range::Days(_) => "Last 30 days",
        Range::Custom => "Between",
    }
}

/// Width of the names of the options.
const LABEL: f32 = 100.0;

/// Under the field: what else the search can be told, as a form. Each
/// change is searched for at once.
fn options(open: &mut Open, ui: &Ui, field: Rect, toggle: Option<&egui::Response>) {
    if !open.options {
        open.calendar = None;
        return;
    }
    let mut done = false;
    let shown = egui::Area::new(egui::Id::unique("search options"))
        .order(egui::Order::Foreground)
        .fixed_pos(field.left_bottom() + egui::vec2(0.0, 6.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style())
                .inner_margin(16.0)
                .show(ui, |ui| {
                    ui.set_width((field.width() - 32.0).max(300.0));
                    // Rows rather than a grid: a row that appears would
                    // be laid over the one before until the next frame.
                    let label = |ui: &mut Ui, text: &str| {
                        let name = ui.add(egui::Label::new(text).selectable(false));
                        let gap = ui.spacing().item_spacing.x;
                        ui.add_space((LABEL - name.rect.width() - gap).max(0.0));
                    };
                    let search = &mut open.search;
                    let calendar = &mut open.calendar;
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        label(ui, "Has the words");
                        ui.add(
                            egui::TextEdit::singleline(&mut search.words)
                                .desired_width(f32::INFINITY),
                        );
                    });
                    ui.add_space(8.0);
                    ui.horizontal_top(|ui| {
                        label(ui, "When");
                        ui.vertical(|ui| {
                            for ranges in [
                                &[Range::All, Range::Minutes(30), Range::Minutes(60)][..],
                                &[Range::Days(1), Range::Days(7), Range::Days(30)],
                                &[Range::Custom],
                            ] {
                                ui.horizontal(|ui| {
                                    for range in ranges {
                                        ui.selectable_value(
                                            &mut search.range,
                                            *range,
                                            range_name(*range),
                                        );
                                    }
                                });
                            }
                        });
                    });
                    if search.range != Range::Custom {
                        *calendar = None;
                    } else {
                        ui.add_space(8.0);
                        for (edge, label_text, hint) in [
                            (Edge::From, "From", "2026-12-01"),
                            (Edge::To, "To", "2026-12-31"),
                        ] {
                            let (text, time, time_hint, time_help) = match edge {
                                Edge::From => (
                                    &mut search.from,
                                    &mut search.from_time,
                                    "00:00",
                                    "Hours:minutes. Empty: from the start of the day",
                                ),
                                Edge::To => (
                                    &mut search.to,
                                    &mut search.to_time,
                                    "23:59",
                                    "Hours:minutes. Empty: to the end of the day",
                                ),
                            };
                            let typed = text.trim().parse::<Date>().ok();
                            let wrong = !text.trim().is_empty() && typed.is_none();
                            let mut edit = egui::TextEdit::singleline(text)
                                .hint_text(hint)
                                .desired_width(110.0);
                            if wrong {
                                edit = edit.text_color(Color32::LIGHT_RED);
                            }
                            ui.horizontal(|ui| {
                                label(ui, label_text);
                                let place = ui.add(edit).on_hover_text("Year-month-day");
                                let on = calendar.is_some_and(|(e, _)| e == edge);
                                let pick = ui
                                    .add(egui::Button::selectable(on, "📅"))
                                    .on_hover_text("Pick the day");
                                // Clicked into, or its button: the month of
                                // the day typed, or this one.
                                if place.gained_focus() || (pick.clicked() && !on) {
                                    let month = typed.unwrap_or_else(times::today);
                                    *calendar = Some((edge, month));
                                } else if pick.clicked() {
                                    *calendar = None;
                                }
                                let wrong = !time.trim().is_empty() && times::typed(time).is_none();
                                let mut edit = egui::TextEdit::singleline(time)
                                    .hint_text(time_hint)
                                    .desired_width(50.0);
                                if wrong {
                                    edit = edit.text_color(Color32::LIGHT_RED);
                                }
                                // A time is of a day: that one first.
                                ui.add_enabled(typed.is_some(), edit)
                                    .on_hover_text(time_help)
                                    .on_disabled_hover_text("Pick the day first");
                            });
                        }
                    }
                    if let Some((edge, month)) = &mut open.calendar {
                        let edge = *edge;
                        ui.add_space(10.0);
                        let text = match edge {
                            Edge::From => &mut search.from,
                            Edge::To => &mut search.to,
                        };
                        let chosen = text.trim().parse::<Date>().ok();
                        // Under the fields, not under their names.
                        let picked = ui
                            .horizontal(|ui| {
                                ui.add_space(LABEL);
                                ui.vertical(|ui| crate::calendar::month(ui, month, chosen))
                                    .inner
                            })
                            .inner;
                        if let Some(day) = picked {
                            *text = day.to_string();
                            // From the start, on to its end.
                            open.calendar = match edge {
                                Edge::From => {
                                    let to = search.to.trim().parse().unwrap_or(day);
                                    Some((Edge::To, to))
                                }
                                Edge::To => None,
                            };
                        }
                    }
                    ui.add_space(10.0);
                    let row = egui::vec2(ui.available_width(), 26.0);
                    let right = egui::Layout::right_to_left(egui::Align::Center);
                    ui.allocate_ui_with_layout(row, right, |ui| {
                        if ui.button("Close").clicked() {
                            done = true;
                        }
                        if ui.button("Reset").clicked() {
                            open.search.range = Range::All;
                            open.search.from.clear();
                            open.search.to.clear();
                            open.search.from_time.clear();
                            open.search.to_time.clear();
                            open.calendar = None;
                        }
                        // What it would share opens in place of the options.
                        done |= open.sharing.button(ui, &open.store);
                    });
                });
        });
    let rect = shown.response.rect;
    let clicked_away = ui.input(|i| {
        i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))
    }) && !toggle.is_some_and(|t| t.hovered());
    let keys = ui.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter));
    if done || clicked_away || keys {
        open.options = false;
        open.calendar = None;
    }
}

/// Which screens the cards show.
fn thumbnails(open: &mut Open, ui: &mut Ui) {
    let screens = open.screens();
    let before = open.prefs.clone();
    // Stays open for more than one click.
    let (response, _) = egui::containers::menu::MenuButton::new(RichText::new("🖼").size(16.0))
        .config(
            egui::containers::menu::MenuConfig::new()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
        )
        .ui(ui, |ui| {
            for screen in &screens {
                let mut on = open.prefs.shows(screen);
                let may = !on || open.prefs.may_hide(screen, &screens);
                let label = open.prefs.label(screen);
                if ui
                    .add_enabled(may, egui::Checkbox::new(&mut on, label))
                    .changed()
                {
                    if on {
                        open.prefs.hidden.remove(screen);
                    } else {
                        open.prefs.hidden.insert(screen.clone());
                    }
                }
            }
        });
    response.on_hover_text("Screens shown on the cards");
    if open.prefs != before {
        open.prefs.save();
    }
}

/// To find out which settings suit real days.
fn tune(open: &mut Open, ui: &mut Ui) {
    let before = open.params.clone();
    let p = &mut open.params;
    ui.horizontal_wrapped(|ui| {
        // Shown as how much changes, as that is what makes a new scene.
        let mut change = ((1.0 - p.alike) * 100.0).round();
        let moved = ui
            .add(
                egui::Slider::new(&mut change, 0.0..=100.0)
                    .suffix(" %")
                    .text("new text to start a scene"),
            )
            .on_hover_text(
                "Text read on the screens a few minutes before a moment is compared \
             with the text after it. Where at least this much of it is new, \
             a new scene begins. Lower: more, shorter scenes. Words always on \
             screen (bars, menus, a system monitor) and words read wrong do not count.",
            )
            .changed();
        if moved {
            p.alike = 1.0 - change / 100.0;
        }
        ui.add(
            egui::Slider::new(&mut p.window, 1..=10)
                .suffix(" min")
                .text("compared"),
        )
        .on_hover_text(
            "How many minutes of text, before and after each moment, are compared. \
                 Longer: a short look elsewhere does not start a scene.",
        );
        ui.add(
            egui::Slider::new(&mut p.shortest, 1..=15)
                .suffix(" min")
                .text("shortest scene"),
        )
        .on_hover_text("Scenes never begin closer together than this.");
        ui.add(
            egui::Slider::new(&mut p.longest, 5..=120)
                .suffix(" min")
                .text("longest scene"),
        )
        .on_hover_text(
            "Longer scenes are divided where the text changes most, or in the \
                 middle of a long conversation. Where nothing changes on screen, \
                 a scene stays whole however long it is.",
        );
        ui.add(
            egui::Slider::new(&mut p.talk, 1..=20)
                .suffix(" min")
                .text("conversation"),
        )
        .on_hover_text(
            "Somebody talking at least this long, with pauses under a minute and \
                 a half, is a conversation: never divided into two scenes.",
        );
        if ui.button("Defaults").clicked() {
            *p = Params::default();
        }
    });
    if open.params != before {
        open.recut();
    }
    let mut lengths: Vec<u64> = open
        .days
        .values()
        .flat_map(|d| d.scenes.iter().map(Scene::minutes))
        .collect();
    lengths.sort_unstable();
    if let Some(middle) = lengths.get(lengths.len() / 2) {
        ui.weak(format!(
            "{} scenes in the {} days read so far, half of them up to {middle} minutes",
            lengths.len(),
            open.days.len()
        ));
    }
}

/// The whole picture, as large as fits.
pub fn fit(size: egui::Vec2, within: Rect) -> Rect {
    if size.x <= 0.0 || size.y <= 0.0 {
        return within;
    }
    let scale = (within.width() / size.x).min(within.height() / size.y);
    Rect::from_center_size(within.center(), size * scale)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).small().weak()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn between_days_and_times() {
        let day: Date = "2026-12-01".parse().unwrap();
        let (start, end) = times::bounds(day);
        let mut search = SearchState {
            range: Range::Custom,
            from: day.to_string(),
            to: day.to_string(),
            ..SearchState::default()
        };
        let asked = |s: &SearchState| (s.filter().from, s.filter().to);
        assert_eq!(asked(&search), (start, end));
        search.from_time = "9:30".into();
        search.to_time = "18:00".into();
        let at = |text| times::at(day, times::typed(text).unwrap());
        // The last minute is included.
        assert_eq!(asked(&search), (at("9:30"), at("18:01")));
        search.to_time = "23:59".into();
        assert_eq!(asked(&search).1, end);
        // Not a time, or of no day: as if it were not there.
        search.from_time = "9:".into();
        search.to.clear();
        assert_eq!(asked(&search), (start, 0));
    }
}
