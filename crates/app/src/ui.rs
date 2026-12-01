//! The window: locked, or showing scenes.

use std::collections::{HashMap, HashSet, VecDeque};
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
use crate::times;
use crate::worker::{Answer, Ask, Key, Size, Worker};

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
    asked: HashSet<Key>,
}

impl Pictures {
    /// Asks for it if it is not there.
    pub fn get(&mut self, worker: &Worker, shot: &Shot, size: Size) -> Option<TextureHandle> {
        let key = key(&shot.found, size);
        if let Some((texture, used)) = self.ready.get_mut(&key) {
            self.clock += 1;
            *used = self.clock;
            return texture.clone();
        }
        if self.asked.insert(key.clone()) {
            if let Some(given_up) = worker.ask(Ask::Image(key, shot.found.clone())) {
                self.asked.remove(&given_up);
            }
        }
        None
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

fn key(found: &Found, size: Size) -> Key {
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
    Days(i64),
    Custom,
}

pub struct SearchState {
    pub words: String,
    pub range: Range,
    pub from: String,
    pub to: String,
    pub without: HashSet<String>,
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
            without: HashSet::new(),
            sent: None,
            id: 0,
            waiting: false,
            results: None,
        }
    }
}

impl SearchState {
    fn filter(&self) -> Filter {
        let start = |date: Date| times::bounds(date).0;
        let (from, to) = match self.range {
            Range::All => (0, 0),
            Range::Days(n) => {
                let first = times::today().checked_sub(jiff::Span::new().days(n - 1));
                (first.map_or(0, start), 0)
            }
            Range::Custom => (
                self.from.trim().parse().map_or(0, start),
                self.to
                    .trim()
                    .parse()
                    .map_or(0, |d: Date| times::bounds(d).1),
            ),
        };
        let mut without: Vec<String> = self.without.iter().cloned().collect();
        without.sort();
        Filter { from, to, without }
    }
}

/// Everything that exists only while unlocked.
pub struct Open {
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
    troubles: VecDeque<String>,
}

impl Open {
    pub fn want_day(&mut self, date: Date) {
        if !self.days.contains_key(&date) && self.asked.insert(date) {
            self.worker.ask(Ask::Day(date));
        }
    }

    /// Screens and tracks seen so far.
    pub fn sources(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .days
            .values()
            .flat_map(|d| &d.scenes)
            .flat_map(|s| s.screens.iter().chain(&s.tracks))
            .cloned()
            .collect();
        all.sort();
        all.dedup();
        all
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

    fn search_if_changed(&mut self) {
        let words = self.search.words.trim().to_owned();
        if words.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            self.search.results = None;
            self.search.waiting = false;
            self.search.sent = None;
            return;
        }
        let now = (words, self.search.filter());
        if self.search.sent.as_ref() != Some(&now) {
            self.search.id += 1;
            self.search.waiting = true;
            self.worker
                .ask(Ask::Search(self.search.id, now.0.clone(), now.1.clone()));
            self.search.sent = Some(now);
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
                Answer::Results(..) => {}
                Answer::Indexed => {
                    self.indexing = false;
                    self.search.sent = None;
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

    fn refresh(&mut self) {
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
    open: Option<Box<Open>>,
    /// Told apart from the summary of the same name: kept while locked.
    params: Params,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, store: Store, lock_after: Duration) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        Self {
            store,
            lock_after,
            used: Instant::now(),
            typed: Zeroizing::new(String::new()),
            refused: None,
            unlocking: false,
            open: None,
            params: Params::default(),
        }
    }

    fn lock(&mut self, ctx: &egui::Context) {
        if let Some(open) = self.open.take() {
            self.params = open.params.clone();
        }
        self.unlocking = false;
        self.typed.zeroize();
        forget(ctx);
    }

    fn unlock(&mut self, ctx: &egui::Context) {
        let typed = std::mem::replace(&mut self.typed, Zeroizing::new(String::new()));
        // Pasted ones often come with a line break.
        let passphrase = Zeroizing::new(typed.trim().to_owned());
        forget(ctx);
        self.refused = None;
        let started = Worker::start(
            self.store.clone(),
            ctx.clone(),
            passphrase,
            self.params.clone(),
        );
        match started {
            Ok(worker) => {
                self.unlocking = true;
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
                    prefs: Prefs::load(),
                    tuning: false,
                    indexing: true,
                    jump: None,
                    troubles: VecDeque::new(),
                }));
            }
            Err(e) => self.refused = Some(format!("{e:#}")),
        }
    }

    fn locked(&mut self, ui: &mut Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.35);
                ui.heading("Wayrecall");
                ui.add_space(12.0);
                if self.unlocking {
                    ui.spinner();
                    return;
                }
                let field = ui.add(
                    egui::TextEdit::singleline(&mut *self.typed)
                        .password(true)
                        .hint_text("Passphrase")
                        .desired_width(380.0),
                );
                // Nothing else here takes the keyboard.
                let entered = ui.input(|i| i.key_pressed(egui::Key::Enter));
                field.request_focus();
                ui.add_space(8.0);
                if (ui.button("Unlock").clicked() || entered) && !self.typed.is_empty() {
                    let ctx = ui.ctx().clone();
                    self.unlock(&ctx);
                }
                if let Some(why) = &self.refused {
                    ui.add_space(8.0);
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
            });
        });
    }
}

/// Text fields remember what was typed, to undo it.
fn forget(ctx: &egui::Context) {
    ctx.memory_mut(|m| *m = egui::Memory::default());
    ctx.set_visuals(egui::Visuals::dark());
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| !i.events.is_empty()) {
            self.used = Instant::now();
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
        let Some(open) = self.open.as_mut().filter(|_| !self.unlocking) else {
            self.locked(ui);
            return;
        };
        ctx.request_repaint_after(Duration::from_secs(5));
        if bar(open, ui) {
            self.lock(&ctx);
            return;
        }
        open.search_if_changed();
        if open.view.is_some() {
            crate::scene::show(open, ui);
        } else {
            crate::home::show(open, ui);
        }
    }
}

/// Search and filters. Whether to lock.
fn bar(open: &mut Open, ui: &mut Ui) -> bool {
    let mut lock = false;
    egui::Panel::top("bar").show(ui, |ui| {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if open.view.is_some() && ui.button("< Back").clicked() {
                close(open);
            }
            let find = ui.add(
                egui::TextEdit::singleline(&mut open.search.words)
                    .hint_text("Search what was seen and said")
                    .desired_width(380.0),
            );
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::F)) {
                find.request_focus();
            }
            if find.changed() && open.view.is_some() {
                close(open);
            }
            if !open.search.words.is_empty() && ui.button("Clear").clicked() {
                open.search.words.clear();
            }
            filters(open, ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                lock = ui.button("Lock").clicked();
                if ui.button("Refresh").clicked() {
                    open.refresh();
                }
                ui.toggle_value(&mut open.tuning, "Scenes");
                thumbnails(open, ui);
                if open.search.waiting || open.indexing {
                    ui.spinner();
                    if open.indexing {
                        ui.weak("indexing");
                    }
                }
            });
        });
        if open.tuning {
            tune(open, ui);
        }
        for trouble in &open.troubles {
            ui.colored_label(ui.visuals().warn_fg_color, trouble);
        }
        ui.add_space(4.0);
    });
    lock
}

pub fn close(open: &mut Open) {
    open.player.stop();
    open.view = None;
}

fn filters(open: &mut Open, ui: &mut Ui) {
    let sources = open.sources();
    let search = &mut open.search;
    let name = |range| match range {
        Range::All => "Any time",
        Range::Days(1) => "Today",
        Range::Days(7) => "Last 7 days",
        Range::Days(_) => "Last 30 days",
        Range::Custom => "Between",
    };
    egui::ComboBox::from_id_salt("range")
        .selected_text(name(search.range))
        .show_ui(ui, |ui| {
            for range in [
                Range::All,
                Range::Days(1),
                Range::Days(7),
                Range::Days(30),
                Range::Custom,
            ] {
                ui.selectable_value(&mut search.range, range, name(range));
            }
        });
    if search.range == Range::Custom {
        for (text, hint) in [
            (&mut search.from, "2026-12-01"),
            (&mut search.to, "2026-12-31"),
        ] {
            let wrong = !text.trim().is_empty() && text.trim().parse::<Date>().is_err();
            let mut edit = egui::TextEdit::singleline(text)
                .hint_text(hint)
                .desired_width(80.0);
            if wrong {
                edit = edit.text_color(Color32::LIGHT_RED);
            }
            ui.add(edit);
        }
    }
    let label = if search.without.is_empty() {
        "All sources".to_owned()
    } else {
        format!("{} sources off", search.without.len())
    };
    ui.menu_button(label, |ui| {
        for source in sources {
            let mut on = !search.without.contains(&source);
            if ui.checkbox(&mut on, &source).changed() {
                if on {
                    search.without.remove(&source);
                } else {
                    search.without.insert(source);
                }
            }
        }
    });
}

/// Which screens the cards show.
fn thumbnails(open: &mut Open, ui: &mut Ui) {
    let screens = open.screens();
    // Always as wide: the menu must not move while it is used.
    let label = "Thumbnails";
    let before = open.prefs.clone();
    // Stays open for more than one click.
    egui::containers::menu::MenuButton::new(label)
        .config(
            egui::containers::menu::MenuConfig::new()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
        )
        .ui(ui, |ui| {
            for screen in &screens {
                let mut on = open.prefs.shows(screen);
                let may = !on || open.prefs.may_hide(screen, &screens);
                if ui
                    .add_enabled(may, egui::Checkbox::new(&mut on, screen))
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
    if open.prefs != before {
        open.prefs.save();
    }
}

/// To find out which settings suit real days.
fn tune(open: &mut Open, ui: &mut Ui) {
    let before = open.params.clone();
    let p = &mut open.params;
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::Slider::new(&mut p.alike, 0.0..=1.0).text("cut below likeness"));
        ui.add(egui::Slider::new(&mut p.window, 1..=10).text("compare min"));
        ui.add(egui::Slider::new(&mut p.shortest, 1..=15).text("shortest min"));
        ui.add(egui::Slider::new(&mut p.longest, 5..=120).text("longest min"));
        ui.add(egui::Slider::new(&mut p.talk, 1..=20).text("conversation min"));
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
