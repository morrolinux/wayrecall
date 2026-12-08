//! One scene: the screens in their places, time from left to right, and what
//! was said.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Key, Painter, Rect, Sense, Stroke,
    StrokeKind, Ui,
};
use jiff::civil::Date;
use wayrecall_view::{printable, Day, Match, Page, Scene, Shot};

use crate::composite::{in_a_row, Edge, Layout, Placed};
use crate::home::{color, SINCE};
use crate::times;
use crate::ui::{self, Open, SearchState, ACCENT};
use crate::worker::{Ask, Size, Want};

/// Longest magnification.
const MOST: f32 = 16.0;

/// One screen, larger than it fits: its middle, from the middle of the frame.
struct Zoom {
    of: String,
    scale: f32,
    pan: egui::Vec2,
}

impl Zoom {
    fn new(of: &str) -> Self {
        Self {
            of: of.to_owned(),
            scale: 1.0,
            pan: egui::Vec2::ZERO,
        }
    }

    /// The picture, wherever it is.
    fn rect(&self, fitted: Rect) -> Rect {
        Rect::from_center_size(fitted.center() + self.pan, fitted.size() * self.scale)
    }

    /// What is under the pointer stays there.
    fn by(&mut self, factor: f32, pointer: egui::Pos2, fitted: Rect) {
        let before = self.scale;
        self.scale = (before * factor).clamp(1.0, MOST);
        let p = pointer - fitted.center();
        self.pan = p + (self.pan - p) * (self.scale / before);
    }

    /// No farther than the edges; all of it, as at first, when not magnified.
    fn keep(&mut self, frame: Rect, fitted: Rect) {
        if self.scale <= 1.0 {
            self.scale = 1.0;
            self.pan = egui::Vec2::ZERO;
            return;
        }
        let room = ((fitted.size() * self.scale - frame.size()) / 2.0).max(egui::Vec2::ZERO);
        self.pan = self.pan.clamp(-room, room);
    }

    /// The wheel magnifies; with Ctrl it moves up and down, with Shift
    /// sideways. Fingers apart or together magnify too.
    fn wheel(&mut self, ui: &Ui, frame: Rect, fitted: Rect) {
        let pointer = ui
            .input(|i| i.pointer.hover_pos())
            .unwrap_or(frame.center());
        for event in ui.input(|i| i.events.clone()) {
            match event {
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    ..
                } => {
                    let step = match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 40.0,
                        egui::MouseWheelUnit::Page => frame.height(),
                    };
                    let d = delta * step;
                    if modifiers.ctrl || modifiers.command {
                        self.pan.y += d.y;
                    } else if modifiers.shift {
                        self.pan.x += if d.x != 0.0 { d.x } else { d.y };
                    } else {
                        self.by((d.y * 0.0025).exp(), pointer, fitted);
                    }
                }
                egui::Event::Zoom(factor) => self.by(factor, pointer, fitted),
                _ => {}
            }
        }
    }
}

const LANE: f32 = 20.0;
/// Room for the names of the lanes: at least an icon, at most this.
const LANE_NAME: std::ops::RangeInclusive<f32> = 36.0..=200.0;
/// Sound is fetched this far ahead.
const AHEAD: u64 = 60_000;
/// Text read this long before a picture may not be on it any more.
const SAME_MS: u64 = 30_000;
/// From this speed on, screens are shown as thumbnails: larger pictures
/// cannot be decoded as fast as they go by.
const THUMBS_FROM: u64 = 64;
/// Moved by hand this recently, screens are shown small: they come at once,
/// and the large picture only where the time stops.
const SETTLE: Duration = Duration::from_millis(150);
/// The least time the lanes show, zoomed in.
const LEAST_MS: u64 = 10_000;

pub struct View {
    date: Date,
    scene: Scene,
    at: u64,
    /// The screen shown alone.
    alone: Option<String>,
    /// Screens hidden and tracks not heard, by a click on their lane.
    off: HashSet<String>,
    /// What the text of the screens took, the last time.
    texts_height: f32,
    /// How it is magnified.
    zoom: Option<Zoom>,
    layouts: HashMap<Vec<String>, Layout>,
    problem: Option<String>,
    followed: u64,
    /// When the time was last moved by hand.
    moved: Option<Instant>,
    /// The last picture shown of each screen, shown until the next one is
    /// there rather than nothing.
    last: HashMap<String, egui::TextureHandle>,
    /// Over this scene only.
    pub search: SearchState,
    /// The scene as it was found, before more or less of the time was shown.
    found_as: (u64, u64),
}

impl View {
    /// With the words searched for over all scenes, if any.
    pub fn new(date: Date, scene: Scene, at: u64, alone: Option<String>, words: &str) -> Self {
        let search = SearchState::within(scene.start, scene.end - 1, words);
        let found_as = (scene.start, scene.end);
        Self {
            found_as,
            date,
            scene,
            at,
            alone,
            off: HashSet::new(),
            texts_height: 0.0,
            zoom: None,
            layouts: HashMap::new(),
            problem: None,
            followed: 0,
            moved: None,
            last: HashMap::new(),
            search,
        }
    }

    /// Where the words are in this scene, by time.
    fn found(&self) -> Vec<&Match> {
        let Some(Ok(results)) = &self.search.results else {
            return Vec::new();
        };
        let mut all: Vec<&Match> = results
            .iter()
            .flat_map(|(_, hit)| &hit.matches)
            .filter(|m| m.first < self.scene.end && m.last >= self.scene.start)
            .collect();
        all.sort_by_key(|m| (self.when(m), m.source.clone()));
        all.dedup_by_key(|m| (self.when(m), m.source.clone()));
        all
    }

    /// When in the scene a match is first.
    fn when(&self, m: &Match) -> u64 {
        m.first.clamp(self.scene.start, self.scene.end - 1)
    }
}

/// More or less of the day, the moment under the pointer staying where it
/// is: `factor` above 1 shows more.
fn stretch(view: &mut View, day: &Day, anchor: u64, share: f32, factor: f32) {
    let (first, last) = recorded(view, day);
    let before = (view.scene.end - view.scene.start) as f64;
    let length = (before * factor as f64)
        .round()
        .clamp(LEAST_MS as f64, (last - first) as f64) as u64;
    let start = anchor
        .saturating_sub((length as f64 * share as f64) as u64)
        .clamp(first, last - length);
    set_time(view, day, start, start + length);
}

/// Earlier or later by `ms`, as long as before, within what was recorded.
fn slide(view: &mut View, day: &Day, ms: i64) {
    let (first, last) = recorded(view, day);
    let length = view.scene.end - view.scene.start;
    let start = view
        .scene
        .start
        .saturating_add_signed(ms)
        .clamp(first, last.saturating_sub(length).max(first));
    set_time(view, day, start, start + length);
}

/// The moment shown, earlier or later by `ms`; past the time shown, the
/// time follows it.
fn jog_by(open: &mut Open, view: &mut View, day: &Day, ms: i64) {
    let (first, last) = recorded(view, day);
    let at = view.at.saturating_add_signed(ms).clamp(first, last - 1);
    if at < view.scene.start {
        slide(view, day, -((view.scene.start - at) as i64));
    } else if at >= view.scene.end {
        slide(view, day, (at + 1 - view.scene.end) as i64);
    }
    seek(open, view, at);
}

/// From the first thing recorded that day to the last, and the scene as
/// found: past them there is nothing to see.
fn recorded(view: &View, day: &Day) -> (u64, u64) {
    let (date_start, date_end) = times::bounds(view.date);
    let times = day
        .shots
        .iter()
        .map(|s| (s.unix_ms, s.unix_ms + 1))
        .chain(day.pages.iter().map(|p| (p.unix_ms, p.unix_ms + 1)))
        .chain(day.said.iter().map(|s| (s.unix_ms, s.end())))
        // The longest piece of sound lasts 30 seconds.
        .chain(day.sounds.iter().map(|s| (s.unix_ms, s.unix_ms + 30_000)))
        .filter(|(t, _)| (date_start..date_end).contains(t));
    let (first, last) = times.fold(view.found_as, |(a, b), (s, e)| (a.min(s), b.max(e)));
    (
        first.max(date_start),
        last.min(date_end).max(first + LEAST_MS),
    )
}

/// The scene from `start` to `end`: the screens and tracks seen in it too,
/// those of the scene as found first.
fn set_time(view: &mut View, day: &Day, start: u64, end: u64) {
    if (start, end) == (view.scene.start, view.scene.end) {
        return;
    }
    let scene = &mut view.scene;
    scene.start = start;
    scene.end = end;
    let within = |t: &u64| (start..end).contains(t);
    for name in day
        .shots
        .iter()
        .filter(|s| within(&s.unix_ms))
        .map(|s| &s.screen)
        .chain(
            day.pages
                .iter()
                .filter(|p| within(&p.unix_ms))
                .map(|p| &p.screen),
        )
    {
        if !scene.screens.contains(name) {
            scene.screens.push(name.clone());
        }
    }
    for said in day.said.iter().filter(|s| within(&s.unix_ms)) {
        if !scene.tracks.contains(&said.track) {
            scene.tracks.push(said.track.clone());
        }
    }
    view.search.within = Some((start, end - 1));
    view.at = view.at.clamp(start, end - 1);
}

/// Goes to where the words are next, or before.
pub fn next_found(open: &mut Open, back: bool) {
    let Some(mut view) = open.view.take() else {
        return;
    };
    let times: Vec<u64> = view.found().iter().map(|m| view.when(m)).collect();
    let to = if back {
        times.iter().rev().find(|t| **t < view.at).or(times.last())
    } else {
        times.iter().find(|t| **t > view.at).or(times.first())
    };
    if let Some(at) = to.copied() {
        seek(open, &mut view, at);
    }
    open.view = Some(view);
}

pub fn show(open: &mut Open, ui: &mut Ui) {
    let Some(mut view) = open.view.take() else {
        return;
    };
    let Some(day) = open.days.get(&view.date).map(|d| d.day.clone()) else {
        open.want_day(view.date);
        egui::CentralPanel::default().show(ui, |ui| ui.spinner());
        open.view = Some(view);
        return;
    };
    let mut keep = keys(open, &mut view, &day, ui);
    open.player.mute(&view.off);
    if open.player.playing() {
        view.at = open.player.at();
        if view.at >= view.scene.end {
            open.player.pause();
            view.at = view.scene.end - 1;
        }
        fetch(open, &view, &day);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(50));
    }
    egui::Panel::bottom("lanes").show(ui, |ui| lanes(open, &mut view, &day, ui));
    egui::Panel::right("said")
        .default_size(300.0)
        .resizable(true)
        .show(ui, |ui| side(open, &mut view, &day, ui));
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(Color32::from_gray(10)))
        .show(ui, |ui| keep &= screens(open, &mut view, &day, ui));
    if keep {
        open.view = Some(view);
    } else {
        ui::close(open);
    }
}

/// Whether to stay.
fn keys(open: &mut Open, view: &mut View, day: &Day, ui: &Ui) -> bool {
    // Not while typing.
    if ui.ctx().memory(|m| m.focused().is_some()) {
        return true;
    }
    let pressed = |k| ui.input(|i| i.key_pressed(k));
    if pressed(Key::Escape) && view.alone.take().is_none() {
        return false;
    }
    if pressed(Key::Space) {
        toggle(open, view);
    }
    if pressed(Key::A) {
        faster(open, view);
    }
    let shown = |s: &&Shot| {
        view.scene.contains(s.unix_ms)
            && !view.off.contains(&s.screen)
            && view.alone.as_ref().is_none_or(|a| *a == s.screen)
    };
    let mut to = None;
    if pressed(Key::ArrowRight) {
        to = day
            .shots
            .iter()
            .filter(shown)
            .map(|s| s.unix_ms)
            .find(|t| *t > view.at);
    }
    if pressed(Key::ArrowLeft) {
        to = day
            .shots
            .iter()
            .rev()
            .filter(shown)
            .map(|s| s.unix_ms)
            .find(|t| *t < view.at);
    }
    if let Some(at) = to {
        seek(open, view, at);
    }
    true
}

fn seek(open: &mut Open, view: &mut View, at: u64) {
    view.at = at.clamp(view.scene.start, view.scene.end - 1);
    view.moved = Some(Instant::now());
    if open.player.playing() {
        play(open, view);
    }
}

fn play(open: &mut Open, view: &mut View) {
    view.problem = open.player.play(view.at).err().map(|e| format!("{e:#}"));
}

fn toggle(open: &mut Open, view: &mut View) {
    if open.player.playing() {
        open.player.pause();
    } else {
        play(open, view);
    }
}

/// Twice as fast, up to the fastest. Plays if it was not.
fn faster(open: &mut Open, view: &mut View) {
    let speed = open.player.speed();
    open.player.set_speed(speed * 2);
    if !open.player.playing() {
        play(open, view);
    }
}

fn fetch(open: &mut Open, view: &View, day: &Day) {
    if !open.player.heard() {
        return;
    }
    for sound in day.sounds.iter().filter(|s| !view.off.contains(&s.track)) {
        // The longest piece lasts 30 seconds.
        let near = sound.unix_ms + 30_000 > view.at && sound.unix_ms < view.at + AHEAD;
        if near {
            if let Some(id) = open.player.want(sound.unix_ms, &sound.track) {
                open.worker
                    .ask(crate::worker::Ask::Sound(id, sound.found.clone()));
            }
        }
    }
}

/// Whether to stay.
fn screens(open: &mut Open, view: &mut View, day: &Day, ui: &mut Ui) -> bool {
    let area = ui.available_rect_before_wrap();
    if view.alone.as_ref().is_some_and(|a| view.off.contains(a)) {
        view.alone = None;
    }
    if let Some(name) = view.alone.clone() {
        let response = ui.allocate_rect(area, Sense::click_and_drag());
        let mut zoom = view
            .zoom
            .take()
            .filter(|z| z.of == name)
            .unwrap_or_else(|| Zoom::new(&name));
        let size = pixels(day, &name, view.at).unwrap_or(vec2(16.0, 9.0));
        let fitted = ui::fit(size, area);
        if response.hovered() {
            zoom.wheel(ui, area, fitted);
        }
        if response.dragged_by(egui::PointerButton::Middle) {
            zoom.pan += response.drag_delta();
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        zoom.keep(area, fitted);
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 2.0, Color32::from_gray(22));
        screen(open, view, day, &painter, zoom.rect(fitted), &name, true);
        view.zoom = Some(zoom);
        menu(open, view, day, &response, &name);
        if response.clicked() {
            view.alone = None;
        }
        return true;
    }
    // Each time shown alone, as at first.
    view.zoom = None;
    let mut placed = placed(day, &view.scene, view.at);
    if placed.is_empty() {
        ui.centered_and_justified(|ui| ui.weak("Only sound"));
        return true;
    }
    placed.retain(|p| !view.off.contains(&p.name));
    if placed.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.weak("Every screen is hidden: click one in the lanes below")
        });
        return true;
    }
    let names: Vec<String> = placed.iter().map(|p| format!("{p:?}")).collect();
    let mut layout = view
        .layouts
        .remove(&names)
        .unwrap_or_else(|| Layout::new(placed));
    let whole = layout.area(area.shrink(8.0));
    let mut clicked = None;
    for (i, s) in layout.screens.clone().iter().enumerate() {
        let rect = layout.rect(s, whole).shrink(2.0);
        let response = ui.interact(rect, ui.scope_id().with(("screen", i)), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                format!("Screen {}", open.prefs.label(&s.name)),
            )
        });
        let painter = ui.painter_at(rect.expand(2.0));
        let large = rect.width() * ui.ctx().pixels_per_point() > 640.0;
        screen(open, view, day, &painter, rect, &s.name, large);
        if response.hovered() {
            painter.rect_stroke(rect, 2.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
        }
        menu(open, view, day, &response, &s.name);
        if response.clicked() {
            clicked = Some(s.name.clone());
        }
    }
    let mut reset = false;
    for (i, (edge, bar)) in layout.edges(whole).into_iter().enumerate() {
        let response = ui.interact(
            bar,
            ui.scope_id().with(("edge", i)),
            Sense::click_and_drag(),
        );
        let (icon, delta, length) = match edge {
            Edge::X(_) => (
                CursorIcon::ResizeHorizontal,
                response.drag_delta().x,
                whole.width(),
            ),
            Edge::Y(_) => (
                CursorIcon::ResizeVertical,
                response.drag_delta().y,
                whole.height(),
            ),
        };
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(icon);
            ui.painter().rect_filled(bar.shrink(2.5), 1.0, ACCENT);
        }
        if response.dragged() {
            layout.drag(edge, delta / length.max(1.0));
        }
        reset |= response.double_clicked();
    }
    if reset {
        layout.reset();
    }
    view.layouts.insert(names, layout);
    if clicked.is_some() {
        view.alone = clicked;
    }
    true
}

/// On a right click: the picture of the screen at this moment, to the
/// clipboard or a file.
fn menu(open: &Open, view: &View, day: &Day, response: &egui::Response, name: &str) {
    response.context_menu(|ui| {
        let Some(shot) = shot(day, &view.scene, name, view.at) else {
            ui.weak("No picture of this moment");
            return;
        };
        if ui.button("Copy picture").clicked() {
            open.worker.ask(Ask::Copy(shot.found.clone()));
            ui.close();
        }
        if ui.button("Save picture as…").clicked() {
            let file = file_name(name, shot.unix_ms);
            open.worker.ask(Ask::Save(shot.found.clone(), file));
            ui.close();
        }
    });
}

/// The screen and when, as a file can be called.
fn file_name(screen: &str, unix_ms: u64) -> String {
    let screen: String = screen
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let when = times::local(unix_ms).strftime("%Y-%m-%d %H.%M.%S");
    format!("{screen} {when}.jpg")
}

/// The screens, where they were.
pub fn placed(day: &Day, scene: &Scene, at: u64) -> Vec<Placed> {
    let known: Vec<Placed> = day
        .screens_at(at)
        .unwrap_or_default()
        .iter()
        .map(|s| Placed {
            name: s.name.clone(),
            place: s.place,
        })
        .collect();
    // Every screen of the scene must have a place.
    let all = |n: &String| known.iter().any(|k| k.name == *n);
    if !known.is_empty() && scene.screens.iter().all(all) {
        known
    } else {
        in_a_row(&scene.screens)
    }
}

/// What a screen was showing.
pub fn shot<'a>(day: &'a Day, scene: &Scene, name: &str, at: u64) -> Option<&'a Shot> {
    let since = scene.start.saturating_sub(SINCE);
    day.shot_at(name, at, since).or_else(|| {
        // Not stored yet at this point: the first of the scene.
        day.shots_in(at, scene.end)
            .iter()
            .find(|s| s.screen == name)
    })
}

/// What is left of a screen at this moment: the picture, or its text.
fn screen(
    open: &mut Open,
    view: &mut View,
    day: &Day,
    painter: &Painter,
    rect: Rect,
    name: &str,
    large: bool,
) {
    painter.rect_filled(rect, 2.0, Color32::from_gray(22));
    let since = view.scene.start.saturating_sub(SINCE);
    let shot = shot(day, &view.scene, name, view.at);
    let page = day.page_at(name, view.at.max(shot.map_or(0, |s| s.unix_ms)), since);
    let words = terms(&view.search.words);
    let Some(shot) = shot else {
        match page {
            Some(page) => {
                let pixels = pixels(day, name, page.unix_ms);
                skeleton(painter, rect, page, pixels, &words);
                note(painter, rect, "text only, the picture is gone");
            }
            None => {
                painter.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    name,
                    FontId::proportional(13.0),
                    Color32::from_gray(90),
                );
            }
        }
        return;
    };
    // Too fast for anything but thumbnails; moved by hand, the small one
    // until the time stops; else until the large one is there, the small one.
    let quick = open.player.speed() >= THUMBS_FROM;
    let moving = view.moved.is_some_and(|m| m.elapsed() < SETTLE);
    if moving {
        painter.ctx().request_repaint_after(
            SETTLE.saturating_sub(view.moved.map_or(SETTLE, |m| m.elapsed())),
        );
    }
    let large = large && !quick;
    let texture = if quick {
        open.pictures
            .get(&open.worker, shot, Size::Tiny, Want::Scrub)
    } else if large && !moving {
        open.pictures
            .get(&open.worker, shot, Size::Large, Want::Scrub)
            .or_else(|| {
                open.pictures
                    .get(&open.worker, shot, Size::Small, Want::Scrub)
            })
    } else {
        open.pictures
            .get(&open.worker, shot, Size::Small, Want::Scrub)
    };
    // Of another moment while this one comes: without what is marked on it.
    let current = texture.is_some();
    let Some(texture) = texture.or_else(|| view.last.get(name).cloned()) else {
        return;
    };
    view.last.insert(name.to_owned(), texture.clone());
    let inner = ui::fit(texture.resolution_vec2(), rect);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    painter.image(texture.id(), inner, uv, Color32::WHITE);

    // Only where it is known to be.
    let same = page.filter(|_| current).filter(|p| {
        p.unix_ms == shot.unix_ms
            || (!shot.full && p.unix_ms <= shot.unix_ms && shot.unix_ms - p.unix_ms <= SAME_MS)
    });
    let size = pixels(day, name, shot.unix_ms).or(shot.full.then(|| texture.resolution_vec2()));
    if let (Some(page), Some(size)) = (same, size.filter(|_| !words.is_empty())) {
        for line in page.lines.iter().filter(|l| has(&l.text, &words)) {
            let r = place(line.place, size, inner).expand(2.0);
            painter.rect_filled(r, 2.0, ACCENT.gamma_multiply(0.22));
            painter.rect_stroke(r, 2.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
        }
    }
    if !shot.full && large {
        let away = shot.unix_ms.abs_diff(view.at) / 1000;
        note(
            painter,
            rect,
            &format!("reduced picture, taken {away} s from this moment"),
        );
    }
}

fn pixels(day: &Day, name: &str, at: u64) -> Option<egui::Vec2> {
    let screen = day.screens_at(at)?.iter().find(|s| s.name == name)?;
    let [w, h] = screen.pixels;
    (w > 0 && h > 0).then(|| vec2(w as f32, h as f32))
}

fn note(painter: &Painter, rect: Rect, text: &str) {
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        FontId::proportional(12.0),
        Color32::from_gray(230),
    );
    let at = rect.left_bottom() + vec2(8.0, -galley.size().y - 8.0);
    let back = Rect::from_min_size(at, galley.size()).expand(4.0);
    painter.rect_filled(back, 3.0, Color32::from_black_alpha(190));
    painter.galley(at, galley, Color32::WHITE);
}

fn place([x, y, w, h]: [u32; 4], size: egui::Vec2, inner: Rect) -> Rect {
    let scale = vec2(inner.width() / size.x, inner.height() / size.y);
    Rect::from_min_size(
        inner.min + vec2(x as f32, y as f32) * scale,
        vec2(w as f32, h as f32) * scale,
    )
}

/// The screen drawn again from its text.
pub fn skeleton(
    painter: &Painter,
    rect: Rect,
    page: &Page,
    pixels: Option<egui::Vec2>,
    words: &[String],
) {
    // Without its size: as far as the text goes.
    let size = pixels.unwrap_or_else(|| {
        page.lines.iter().fold(vec2(1280.0, 720.0), |s, l| {
            vec2(
                s.x.max(l.place[0].saturating_add(l.place[2]) as f32),
                s.y.max(l.place[1].saturating_add(l.place[3]) as f32),
            )
        })
    });
    let inner = ui::fit(size, rect);
    painter.rect_filled(inner, 2.0, Color32::from_gray(30));
    let painter = painter.with_clip_rect(inner.intersect(painter.clip_rect()));
    for line in &page.lines {
        let r = place(line.place, size, inner);
        let marked = has(&line.text, words);
        // Too small to read: a bar shows where it was.
        if r.height() < 5.0 {
            painter.rect_filled(
                r.shrink2(vec2(0.0, r.height() * 0.2)),
                0.0,
                Color32::from_gray(85),
            );
        } else {
            let color = if marked {
                ACCENT
            } else {
                Color32::from_gray(200)
            };
            painter.text(
                r.left_center(),
                Align2::LEFT_CENTER,
                printable(&line.text),
                FontId::proportional((r.height() * 0.8).min(40.0)),
                color,
            );
        }
    }
}

/// The words searched for, as the index takes them apart.
pub fn terms(words: &str) -> Vec<String> {
    words
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn has(text: &str, words: &[String]) -> bool {
    let text = text.to_lowercase();
    text.split(|c: char| !c.is_alphanumeric())
        .any(|w| words.iter().any(|t| w.starts_with(t.as_str())))
}

/// Round, with a triangle to play and two bars to pause.
fn play_button(ui: &mut Ui, rect: Rect, playing: bool) -> egui::Response {
    let what = if playing { "Pause" } else { "Play" };
    let response = ui
        .interact(rect, ui.scope_id().with("play"), Sense::click())
        .on_hover_text(format!(
            "{what} (Space)\nFaster: A, twice as fast each time, up to 128×, \
             thumbnails from 64×; as recorded again once paused"
        ));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, what));
    let painter = ui.painter();
    let (fill, ink) = if response.hovered() {
        (ACCENT, Color32::BLACK)
    } else {
        (Color32::from_gray(70), Color32::from_gray(235))
    };
    let c = rect.center();
    painter.circle_filled(c, rect.width() / 2.0, fill);
    if playing {
        for dx in [-4.0, 4.0] {
            let bar = Rect::from_center_size(c + vec2(dx, 0.0), vec2(4.0, 13.0));
            painter.rect_filled(bar, 1.0, ink);
        }
    } else {
        // A little right of the middle: it looks centred so.
        let points = vec![
            c + vec2(-4.0, -7.5),
            c + vec2(-4.0, 7.5),
            c + vec2(8.0, 0.0),
        ];
        painter.add(egui::Shape::convex_polygon(points, ink, Stroke::NONE));
    }
    response
}

/// Time from left to right: pictures of each screen, and voices.
fn lanes(open: &mut Open, view: &mut View, day: &Day, ui: &mut Ui) {
    ui.add_space(6.0);
    let found: Vec<(u64, String)> = view
        .found()
        .iter()
        .map(|m| (view.when(m), m.source.clone()))
        .collect();
    let row = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 36.0));
    ui.allocate_rect(row, Sense::hover());
    let part =
        |ui: &mut Ui, layout| ui.new_child(egui::UiBuilder::new().max_rect(row).layout(layout));
    let mut left = part(ui, egui::Layout::left_to_right(egui::Align::Center));
    left.monospace(times::seconds(view.at));
    left.label(ui::small(format!(
        "{}, {} to {}",
        times::title(view.date),
        times::clock(view.scene.start),
        times::clock(view.scene.end)
    )));
    if let Some(problem) = &view.problem {
        left.colored_label(left.visuals().warn_fg_color, problem);
    }
    let mut right = part(ui, egui::Layout::right_to_left(egui::Align::Center));
    if (view.scene.start, view.scene.end) != view.found_as {
        let (start, end) = view.found_as;
        let back = right.button("Scene as found").on_hover_text(format!(
            "{} to {}; {}+wheel over the lanes shows more or less",
            times::clock(start),
            times::clock(end),
            open.prefs.wheel_keys().zoom.name()
        ));
        if back.clicked() {
            set_time(view, day, start, end);
        }
    }
    if let Some(name) = view.alone.clone() {
        let shown = open.prefs.label(&name);
        if right.button(format!("{shown}: show all screens")).clicked() {
            view.alone = None;
        }
    }
    if !view.search.words.trim().is_empty() && !view.search.waiting {
        let count = match found.len() {
            0 => "not in this scene".to_owned(),
            1 => "found once".to_owned(),
            n => format!("found {n} times"),
        };
        right
            .label(ui::small(count))
            .on_hover_text("Enter in the search: the next one; Shift+Enter: the one before");
    }
    let button = Rect::from_center_size(row.center(), vec2(32.0, 32.0));
    if play_button(ui, button, open.player.playing()).clicked() {
        toggle(open, view);
    }
    let speed = open.player.speed();
    if speed > 1 {
        let mut said = format!("{speed}×");
        if !open.player.heard() {
            said += ", no sound";
        }
        if speed >= THUMBS_FROM {
            said += ", thumbnails";
        }
        ui.painter().text(
            button.right_center() + vec2(10.0, 0.0),
            Align2::LEFT_CENTER,
            said,
            FontId::proportional(13.0),
            ACCENT,
        );
    }
    ui.add_space(4.0);
    let scene = view.scene.clone();
    let rows = scene.screens.len() + scene.tracks.len();
    let size = vec2(ui.available_width(), rows as f32 * LANE + 6.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    // As wide as the longest name of a screen, beside its icon.
    let widest = scene
        .screens
        .iter()
        .map(|name| {
            let galley = ui.painter().layout_no_wrap(
                open.prefs.label(name),
                FontId::proportional(12.0),
                Color32::WHITE,
            );
            galley.size().x + 36.0
        })
        .fold(*LANE_NAME.start(), f32::max)
        .min(*LANE_NAME.end());
    let time = Rect::from_min_max(pos2(rect.left() + widest, rect.top()), rect.max);
    // The wheel with its key: more or less of the time, around the pointer;
    // with the other, or sideways, earlier or later.
    let keys = open.prefs.wheel_keys();
    let pointer = ui
        .input(|i| i.pointer.hover_pos())
        .filter(|p| time.contains(*p));
    if let Some(p) = pointer {
        let (mut by, mut along, mut jog) = (0.0, 0.0, 0.0);
        for event in ui.input(|i| i.events.clone()) {
            if let egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } = event
            {
                let step = match unit {
                    egui::MouseWheelUnit::Point => 1.0,
                    egui::MouseWheelUnit::Line => 40.0,
                    egui::MouseWheelUnit::Page => time.width(),
                };
                // Some desktops turn the wheel sideways with a key held.
                let either = if delta.y != 0.0 { delta.y } else { delta.x };
                if keys.zoom.held(&modifiers) {
                    by += either * step;
                } else if keys.pan.held(&modifiers) {
                    along += either * step;
                } else if keys.jog.held(&modifiers) {
                    jog += either * step;
                } else if modifiers.is_none() {
                    along += delta.x * step;
                }
            }
        }
        if by != 0.0 {
            let share = ((p.x - time.left()) / time.width()).clamp(0.0, 1.0);
            let length = (view.scene.end - view.scene.start) as f32;
            let anchor = view.scene.start + (length * share) as u64;
            stretch(view, day, anchor, share, (-by * 0.004).exp());
        }
        if along != 0.0 {
            // As far in time as the wheel went in points: down or left, later.
            let per_point =
                (view.scene.end - view.scene.start) as f64 / time.width().max(1.0) as f64;
            slide(view, day, (-along as f64 * per_point) as i64);
        }
        if jog != 0.0 {
            // Half as far as the wheel went, in points: fine enough for one
            // picture at a time, zoomed in. Down, later, as it slides.
            let per_point =
                (view.scene.end - view.scene.start) as f64 / time.width().max(1.0) as f64;
            let ms = (-jog as f64 * 0.5 * per_point) as i64;
            let ms = if ms == 0 { -jog.signum() as i64 } else { ms };
            jog_by(open, view, day, ms);
        }
    }
    let scene = view.scene.clone();
    // A lane more: room for it from the next frame.
    if scene.screens.len() + scene.tracks.len() != rows {
        ui.ctx().request_repaint();
    }
    let length = (scene.end - scene.start).max(1) as f32;
    let x = |at: u64| {
        let share = at.saturating_sub(scene.start) as f32 / length;
        time.left() + time.width() * share.min(1.0)
    };
    let painter = ui.painter_at(rect);
    let mut switched = None;
    for (i, name) in scene.screens.iter().chain(&scene.tracks).enumerate() {
        let top = rect.top() + i as f32 * LANE;
        let lane =
            Rect::from_min_size(pos2(time.left(), top + 2.0), vec2(time.width(), LANE - 4.0));
        let is_screen = i < scene.screens.len();
        let off = view.off.contains(name);
        // The name: a click hides the screen, or silences the track.
        let label = Rect::from_min_max(pos2(rect.left(), top), pos2(time.left() - 4.0, top + LANE));
        // Screens by name; the tracks by their icon alone.
        let shown = match is_screen {
            true => open.prefs.label(name),
            false => match name.as_str() {
                "microphone" => "Microphone".to_owned(),
                "system audio" => "System audio".to_owned(),
                other => other.to_owned(),
            },
        };
        let named = match shown == *name || !is_screen {
            true => shown.clone(),
            false => format!("{shown} ({name})"),
        };
        let hover = match (is_screen, off) {
            (true, false) => format!("{named}: click to hide it"),
            (true, true) => format!("{named}: hidden, click to show it"),
            (false, false) => format!("{named}: click to mute it"),
            (false, true) => format!("{named}: muted, click to hear it"),
        };
        let response = ui
            .interact(label, ui.scope_id().with(("lane", i)), Sense::click())
            .on_hover_text(hover);
        response
            .widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, !off, &named));
        if response.clicked() {
            switched = Some(name.clone());
        }
        let mut ink = match (off, response.hovered()) {
            (_, true) => ui.visuals().strong_text_color(),
            (false, false) => ui.visuals().text_color(),
            (true, false) => ui.visuals().weak_text_color().gamma_multiply(0.6),
        };
        if response.hovered() {
            painter.rect_filled(label, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let glyph =
            Rect::from_center_size(pos2(rect.left() + 11.0, lane.center().y), vec2(13.0, 13.0));
        let draw = match is_screen {
            true => crate::chrome::screen,
            false => track_icon(name),
        };
        if !is_screen && !off {
            ink = color(name);
        }
        draw(&painter, glyph, ink);
        if off {
            crate::chrome::struck(&painter, glyph.expand(1.5), ink);
        }
        if is_screen {
            // What does not fit is cut.
            let clip = Rect::from_min_max(pos2(glyph.right() + 6.0, label.top()), label.max);
            painter
                .with_clip_rect(clip.intersect(painter.clip_rect()))
                .text(
                    pos2(clip.left(), lane.center().y),
                    Align2::LEFT_CENTER,
                    &shown,
                    FontId::proportional(12.0),
                    ink,
                );
        }
        painter.rect_filled(lane, 2.0, ui.visuals().faint_bg_color);
        let mut painter = painter.clone();
        if off {
            painter.multiply_opacity(0.3);
        }
        if is_screen {
            for shot in day
                .shots
                .iter()
                .filter(|s| s.screen == *name && scene.contains(s.unix_ms))
            {
                painter.vline(
                    x(shot.unix_ms),
                    lane.y_range(),
                    Stroke::new(1.0, Color32::from_gray(130)),
                );
            }
        } else {
            for said in day
                .said
                .iter()
                .filter(|s| s.track == *name && scene.contains(s.unix_ms))
            {
                let end = x(said.end()).max(x(said.unix_ms) + 2.0);
                let bar = Rect::from_x_y_ranges(x(said.unix_ms)..=end, lane.y_range());
                painter.rect_filled(bar, 1.0, color(name));
            }
        }
        // Where the words are.
        for (at, _) in found.iter().filter(|(_, source)| source == name) {
            let mark = pos2(x(*at), lane.center().y);
            painter.circle(mark, 3.5, ACCENT, Stroke::new(1.0, Color32::BLACK));
        }
    }
    if let Some(name) = switched {
        if !view.off.remove(&name) {
            view.off.insert(name);
        }
    }
    let painter = ui.painter_at(rect);
    painter.vline(x(view.at), time.y_range(), Stroke::new(2.0, ACCENT));
    let from_time = ui
        .input(|i| i.pointer.press_origin())
        .is_some_and(|p| time.contains(p));
    let on_time = response.interact_pointer_pos().filter(|_| from_time);
    if let Some(p) = on_time {
        let share = ((p.x - time.left()) / time.width()).clamp(0.0, 1.0);
        seek(open, view, scene.start + (length * share) as u64);
    }
    scrollbar(view, day, ui, rect, time);
}

/// Below the lanes, shown when the pointer comes near: where in the day the
/// time shown is, to drag.
fn scrollbar(view: &mut View, day: &Day, ui: &mut Ui, lanes: Rect, time: Rect) {
    const TALL: f32 = 8.0;
    const NEAR: f32 = 24.0;
    let (strip, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), TALL + 4.0),
        Sense::click_and_drag(),
    );
    let track = Rect::from_x_y_ranges(
        time.x_range(),
        strip.center().y - TALL / 2.0..=strip.center().y + TALL / 2.0,
    );
    let (first, last) = recorded(view, day);
    let whole = (last - first).max(1) as f32;
    let shown = (view.scene.end - view.scene.start) as f32;
    // All of it shown: nothing to scroll.
    if shown >= whole {
        return;
    }
    let x = |at: u64| track.left() + track.width() * (at.saturating_sub(first) as f32 / whole);
    let wide = (track.width() * shown / whole).max(24.0);
    let left = x(view.scene.start).min(track.right() - wide);
    let thumb = Rect::from_min_size(pos2(left, track.top()), vec2(wide, TALL));
    let near = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| {
        time.x_range().contains(p.x) && p.y >= lanes.bottom() - NEAR && p.y <= strip.bottom()
    });
    let shows = ui
        .ctx()
        .animate_bool(response.id.with("shows"), near || response.dragged());
    if shows <= 0.0 {
        return;
    }
    // A press outside the handle takes it there, by its middle.
    if response.drag_started() || response.clicked() {
        if let Some(p) = response
            .interact_pointer_pos()
            .filter(|p| !thumb.contains(*p))
        {
            let share = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
            let middle = first + (whole * share) as u64;
            let start = middle.saturating_sub(shown as u64 / 2);
            slide(view, day, start as i64 - view.scene.start as i64);
        }
    }
    if response.dragged() {
        let dx = response.drag_delta().x;
        slide(view, day, (dx * whole / track.width()) as i64);
    }
    let hot = response.dragged() || response.hovered();
    let painter = ui.painter();
    painter.rect_filled(
        track,
        TALL / 2.0,
        ui.visuals().faint_bg_color.gamma_multiply(shows),
    );
    let fill = if hot { ACCENT } else { Color32::from_gray(120) };
    painter.rect_filled(thumb, TALL / 2.0, fill.gamma_multiply(shows));
    // The moment shown, on the bar too.
    let at = x(view.at);
    painter.vline(
        at,
        track.y_range(),
        Stroke::new(1.5, ACCENT.gamma_multiply(shows)),
    );
    if hot {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }
}

/// What was said, or the text of the screen shown alone.
fn side(open: &mut Open, view: &mut View, day: &Day, ui: &mut Ui) {
    ui.add_space(6.0);
    let words = terms(&view.search.words);
    let mut to = None;
    // One line is followed: of those said at once, the last begun.
    let current = day
        .said
        .iter()
        .filter(|s| view.scene.contains(s.unix_ms) && (s.unix_ms..s.end()).contains(&view.at))
        .map(|s| s.unix_ms)
        .max();
    // The text of the screens, below and apart: as tall as its headers, and
    // taller when they are opened.
    let names: Vec<String> = match &view.alone {
        Some(name) => vec![name.clone()],
        None => placed(day, &view.scene, view.at)
            .into_iter()
            .map(|p| p.name)
            .filter(|n| !view.off.contains(n))
            .collect(),
    };
    let since = view.scene.start.saturating_sub(SINCE);
    let pages: Vec<(String, &Page)> = names
        .into_iter()
        .filter_map(|name| Some((name.clone(), day.page_at(&name, view.at, since)?)))
        .collect();
    let most = ui.available_height() * 0.6;
    if !pages.is_empty() {
        // As tall as what it held the frame before, up to a part of the
        // side: a panel takes the room it is given, not what it needs.
        let tall = view.texts_height.clamp(20.0, most);
        let shown = egui::Panel::bottom("screen texts")
            .resizable(false)
            .show_separator_line(true)
            .exact_size(tall + 8.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("screen texts")
                    .max_height(tall)
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        for (i, (name, page)) in pages.iter().enumerate() {
                            if i > 0 {
                                ui.separator();
                            }
                            let title = format!("Text on {}", open.prefs.label(name));
                            egui::CollapsingHeader::new(title)
                                .id_salt(("text on", name))
                                .default_open(view.alone.is_some())
                                .show(ui, |ui| {
                                    for line in &page.lines {
                                        let mut text =
                                            egui::RichText::new(printable(&line.text)).small();
                                        if has(&line.text, &words) {
                                            text = text.color(ACCENT);
                                        }
                                        ui.add(egui::Label::new(text).wrap());
                                    }
                                });
                        }
                        // What it holds, whatever is seen of it.
                        ui.min_rect().height()
                    })
                    .inner
            });
        let needed = shown.inner;
        if (needed - view.texts_height).abs() > 1.0 {
            view.texts_height = needed;
            ui.ctx().request_repaint();
        }
    }
    // Scrolled by hand: the time follows the text, and not the other way.
    let said_area = ui.available_rect_before_wrap();
    let over = ui.rect_contains_pointer(said_area);
    let by_hand = over
        && ui.input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, egui::Event::MouseWheel { .. }))
                || i.smooth_scroll_delta != egui::Vec2::ZERO
                || (i.pointer.primary_down()
                    && i.pointer
                        .press_origin()
                        .is_some_and(|p| p.x > said_area.right() - 14.0))
        });
    let mut rows: Vec<(Rect, u64)> = Vec::new();
    let output = egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            let mut any = false;
            for said in day.said.iter().filter(|s| view.scene.contains(s.unix_ms)) {
                any = true;
                let now = (said.unix_ms..said.end()).contains(&view.at);
                let response = ui
                    .scope(|ui| {
                        ui.horizontal(|ui| {
                            let (glyph, _) =
                                ui.allocate_exact_size(vec2(13.0, 13.0), Sense::hover());
                            track_icon(&said.track)(ui.painter(), glyph, color(&said.track));
                            ui.label(ui::small(times::seconds(said.unix_ms)));
                        });
                        let mut text = egui::RichText::new(printable(&said.text));
                        if now {
                            text = text.strong();
                        }
                        if has(&said.text, &words) {
                            text = text.color(ACCENT);
                        }
                        ui.add(egui::Label::new(text).wrap().sense(Sense::click()))
                    })
                    .inner;
                if response.clicked() {
                    to = Some(said.unix_ms);
                }
                if !by_hand && current == Some(said.unix_ms) && view.followed != said.unix_ms {
                    view.followed = said.unix_ms;
                    response.scroll_to_me(Some(egui::Align::Center));
                }
                rows.push((response.rect, said.unix_ms));
                ui.add_space(6.0);
            }
            if !any {
                ui.weak("Nothing said");
            }
        });
    // The line in the middle of what is seen; the last one, past them.
    let middle = output.inner_rect.center().y;
    let line = rows
        .iter()
        .take_while(|(rect, _)| rect.top() <= middle)
        .last()
        .map(|(_, at)| *at);
    if let Some(at) = line.filter(|at| by_hand && current != Some(*at)) {
        view.followed = at;
        to = Some(at);
    }
    if let Some(at) = to {
        seek(open, view, at);
    }
}

/// What stands for a track: the microphone, or what came out of the speakers.
fn track_icon(track: &str) -> crate::chrome::Draw {
    match track {
        "microphone" => crate::chrome::microphone,
        _ => crate::chrome::speaker,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(date: Date) -> View {
        let (day, _) = times::bounds(date);
        let start = day + 10 * 3_600_000;
        let scene = Scene {
            start,
            end: start + 600_000,
            screens: vec!["DP-1".into()],
            cover: None,
            tracks: Vec::new(),
        };
        View::new(date, scene, start + 300_000, None, "")
    }

    #[test]
    fn the_time_under_the_pointer_stays() {
        let date: Date = "2026-12-06".parse().unwrap();
        let mut v = view(date);
        // Something said an hour before the scene, and ten minutes after.
        let mut day = Day::default();
        let (first, last) = (v.found_as.0 - 3_600_000, v.found_as.1 + 600_000);
        for t in [first, last - 1000] {
            day.said.push(wayrecall_view::Said {
                unix_ms: t,
                ms: 1000,
                track: "microphone".into(),
                text: "hello".into(),
            });
        }
        // A quarter of the way: there it stays, twice as long.
        let anchor = v.scene.start + 150_000;
        stretch(&mut v, &day, anchor, 0.25, 2.0);
        assert_eq!(v.scene.end - v.scene.start, 1_200_000);
        assert_eq!(v.scene.start + 300_000, anchor);
        assert_eq!(v.search.within, Some((v.scene.start, v.scene.end - 1)));
        // Not past what was recorded, nor shorter than the least.
        stretch(&mut v, &day, first, 0.0, 1000.0);
        assert_eq!((v.scene.start, v.scene.end), (first, last));
        stretch(&mut v, &day, first + 5_000, 0.5, 0.0);
        assert_eq!((v.scene.start, v.scene.end), (first, first + LEAST_MS));
        assert!(v.scene.contains(v.at));
        // Sliding keeps the length, and stops at the ends.
        slide(&mut v, &day, 60_000);
        assert_eq!(
            (v.scene.start, v.scene.end),
            (first + 60_000, first + 60_000 + LEAST_MS)
        );
        slide(&mut v, &day, i64::MAX / 2);
        assert_eq!((v.scene.start, v.scene.end), (last - LEAST_MS, last));
        slide(&mut v, &day, -i64::MAX / 2);
        assert_eq!(v.scene.start, first);
    }

    #[test]
    fn screens_seen_around_join() {
        let date: Date = "2026-12-06".parse().unwrap();
        let mut v = view(date);
        let mut day = Day::default();
        day.said.push(wayrecall_view::Said {
            unix_ms: v.scene.end + 60_000,
            ms: 1000,
            track: "microphone".into(),
            text: "hello".into(),
        });
        let (start, end) = (v.scene.start, v.scene.end + 120_000);
        set_time(&mut v, &day, start, end);
        assert_eq!(v.scene.tracks, ["microphone"]);
    }
}
