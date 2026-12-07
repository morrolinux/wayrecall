//! Scenes as cards, by day, the newest first; or those found.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui,
};
use jiff::civil::Date;
use wayrecall_view::{printable, Day, Scene, SceneHit, Shot};

use crate::composite::{Layout, Placed};
use crate::prefs::Prefs;
use crate::scene::View;
use crate::times;
use crate::ui::{self, Open, ACCENT};
use crate::worker::{Size, Want};

const CARD: egui::Vec2 = vec2(250.0, 190.0);
const PICTURE: f32 = 141.0;
const SPACE: f32 = 12.0;
const TITLE: f32 = 38.0;
const SCRUB: f32 = 74.0;
/// Height of a day not read yet.
const GUESS: f32 = 300.0;

/// What a click asks for.
struct Chosen {
    date: Date,
    scene: Scene,
    at: u64,
    screen: Option<String>,
}

pub fn show(open: &mut Open, ui: &mut Ui) {
    let mut chosen = None;
    if let Some(results) = open.search.results.take() {
        egui::CentralPanel::default().show(ui, |ui| {
            match &results {
                Ok(found) if found.is_empty() => {
                    ui.centered_and_justified(|ui| ui.weak("Nothing found"));
                }
                Ok(found) => chosen = results_grid(open, ui, found),
                Err(why) => {
                    ui.centered_and_justified(|ui| ui.weak(why));
                }
            };
        });
        if open.search.results.is_none() {
            open.search.results = Some(results);
        }
    } else {
        egui::Panel::right("dates")
            .exact_size(SCRUB)
            .resizable(false)
            .show(ui, |ui| scrubber(open, ui));
        egui::CentralPanel::default().show(ui, |ui| chosen = timeline(open, ui));
    }
    if let Some(c) = chosen {
        // The keys are for the scene now.
        ui.ctx().memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        let words = open.search.words.clone();
        open.view = Some(View::new(c.date, c.scene, c.at, c.screen, &words));
        open.player.set_speed(1);
    }
}

fn columns(width: f32) -> usize {
    (((width + SPACE) / (CARD.x + SPACE)) as usize).max(1)
}

fn height(open: &Open, date: Date, columns: usize) -> f32 {
    let Some(day) = open.days.get(&date) else {
        return GUESS;
    };
    let shown = day.scenes.iter().filter(|s| open.search.keeps(s)).count();
    match shown {
        0 => 0.0,
        n => TITLE + n.div_ceil(columns) as f32 * (CARD.y + SPACE),
    }
}

fn timeline(open: &mut Open, ui: &mut Ui) -> Option<Chosen> {
    let dates = open.shown_dates();
    if dates.is_empty() {
        let said = match open.search.days() {
            Some(_) => "Nothing recorded in these days",
            None => "Nothing recorded yet",
        };
        ui.centered_and_justified(|ui| ui.weak(said));
        return None;
    }
    let columns = columns(ui.available_width() - 16.0);
    let heights: Vec<f32> = dates.iter().map(|d| height(open, *d, columns)).collect();
    if heights.iter().all(|h| *h == 0.0) {
        ui.centered_and_justified(|ui| ui.weak("Nothing recorded in this time"));
        return None;
    }
    // The dates at the side are the scroll bar.
    let mut area = egui::ScrollArea::vertical()
        .auto_shrink(false)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
    if let Some(date) = open.jump.take() {
        let before = dates.iter().take_while(|d| **d > date).count();
        area = area.vertical_scroll_offset(heights[..before].iter().sum());
    } else if let Some(y) = open.scroll_to.take() {
        area = area.vertical_scroll_offset(y);
    }
    let mut chosen = None;
    let output = area.show_viewport(ui, |ui, viewport| {
        ui.set_height(heights.iter().sum());
        let origin = ui.min_rect().left_top();
        // A screen further either way is got ready, the one below first.
        let near = viewport.expand2(vec2(0.0, viewport.height()));
        let seen = |top: f32, bottom: f32, area: Rect| bottom >= area.top() && top <= area.bottom();
        let mut later = Vec::new();
        let mut y = 0.0;
        for (date, height) in dates.iter().zip(&heights) {
            let top = y;
            y += height;
            if !seen(top, y, near) {
                continue;
            }
            open.want_day(*date);
            let Some(day) = open.days.get(date) else {
                ui.painter().text(
                    origin + vec2(4.0, top + 10.0),
                    Align2::LEFT_TOP,
                    format!("{} ...", times::title(*date)),
                    FontId::proportional(17.0),
                    ui.visuals().weak_text_color(),
                );
                continue;
            };
            let data = day.day.clone();
            let scenes: Vec<Scene> = day
                .scenes
                .iter()
                .filter(|s| open.search.keeps(s))
                .cloned()
                .collect();
            if scenes.is_empty() {
                continue;
            }
            ui.painter().text(
                origin + vec2(4.0, top + 10.0),
                Align2::LEFT_TOP,
                times::title(*date),
                FontId::proportional(17.0),
                ui.visuals().strong_text_color(),
            );
            // Within a day, the newest first as well.
            for (i, scene) in scenes.iter().rev().enumerate() {
                let place = vec2(
                    (i % columns) as f32 * (CARD.x + SPACE),
                    top + TITLE + (i / columns) as f32 * (CARD.y + SPACE),
                );
                if !seen(place.y, place.y + CARD.y, viewport) {
                    if seen(place.y, place.y + CARD.y, near) {
                        later.push((place.y < viewport.top(), data.clone(), scene.clone()));
                    }
                    continue;
                }
                let rect = Rect::from_min_size(origin + place, CARD);
                if let Some(at) = card(open, ui, rect, &data, scene, None) {
                    chosen = Some(Chosen {
                        date: *date,
                        scene: scene.clone(),
                        at: at.0,
                        screen: at.1,
                    });
                }
            }
        }
        // Below, then above, each from the nearest.
        let (above, below): (Vec<_>, Vec<_>) = later.into_iter().partition(|(up, _, _)| *up);
        for (_, day, scene) in below.iter().chain(above.iter().rev()) {
            get_ready(open, day, scene);
        }
    });
    let mut start = 0.0;
    open.rail = Rail {
        starts: dates
            .iter()
            .zip(&heights)
            .map(|(date, height)| {
                let at = start;
                start += height;
                (*date, at)
            })
            .collect(),
        total: start,
        top: output.state.clamped_offset().y,
        seen: output.inner_rect.height(),
    };
    chosen
}

/// The days, one above the other, as the scroll bar shows them.
#[derive(Default)]
pub struct Rail {
    /// Where each day begins.
    starts: Vec<(Date, f32)>,
    total: f32,
    /// What is seen: from, and how much.
    top: f32,
    seen: f32,
}

impl Rail {
    /// The day at this height.
    fn date_at(&self, y: f32) -> Option<Date> {
        self.starts
            .iter()
            .take_while(|(_, start)| *start <= y)
            .last()
            .or(self.starts.first())
            .map(|(date, _)| *date)
    }
}

fn results_grid(open: &mut Open, ui: &mut Ui, found: &[(Date, SceneHit)]) -> Option<Chosen> {
    let columns = columns(ui.available_width() - 16.0);
    let rows = found.len().div_ceil(columns);
    let mut chosen = None;
    egui::ScrollArea::vertical()
        .id_salt("results")
        .auto_shrink(false)
        .show_viewport(ui, |ui, viewport| {
            ui.set_height(rows as f32 * (CARD.y + SPACE));
            let origin = ui.min_rect().left_top();
            for (i, (date, hit)) in found.iter().enumerate() {
                let place = vec2(
                    (i % columns) as f32 * (CARD.x + SPACE),
                    (i / columns) as f32 * (CARD.y + SPACE),
                );
                if place.y + CARD.y < viewport.top() || place.y > viewport.bottom() {
                    continue;
                }
                let rect = Rect::from_min_size(origin + place, CARD);
                let Some(day) = open.days.get(date).map(|d| d.day.clone()) else {
                    open.want_day(*date);
                    ui.painter()
                        .rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
                    continue;
                };
                if let Some(at) = card(open, ui, rect, &day, &hit.scene, Some(hit)) {
                    chosen = Some(Chosen {
                        date: *date,
                        scene: hit.scene.clone(),
                        at: at.0,
                        screen: at.1,
                    });
                }
            }
        });
    chosen
}

/// When clicked: the moment, and the screen to look at.
fn card(
    open: &mut Open,
    ui: &mut Ui,
    rect: Rect,
    day: &Day,
    scene: &Scene,
    hit: Option<&SceneHit>,
) -> Option<(u64, Option<String>)> {
    let response = ui.interact(
        rect,
        ui.scope_id().with(("card", scene.start, hit.is_some())),
        Sense::click(),
    );
    let name = format!(
        "Scene at {}, {} minutes",
        times::clock(scene.start),
        scene.minutes()
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    let picture = Rect::from_min_size(rect.min, vec2(rect.width(), PICTURE));
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
    painter.rect_filled(picture, 6.0, Color32::from_gray(12));

    // The best match: on a screen that is shown, if there is one.
    let shown = |m: &&wayrecall_view::Match| {
        scene.screens.contains(&m.source) && open.prefs.shows(&m.source)
    };
    let best = hit.and_then(|h| h.matches.iter().find(shown).or(h.matches.first()));
    let on_screen = best.filter(shown);
    let mut at = match best {
        Some(m) => m.first.clamp(scene.start, scene.end - 1),
        None => resting(day, scene),
    };
    let rest = at;
    // Moving over a card goes through the scene.
    let mut progress = None;
    if let Some(pointer) = response.hover_pos().filter(|_| hit.is_none()) {
        let share = ((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        at = scene.start + ((scene.end - scene.start) as f32 * share) as u64;
        at = at.min(scene.end - 1);
        progress = Some(rect.left() + rect.width() * share);
    }
    let quote = best.map(|m| printable(&m.text)).or_else(|| {
        let said = day.said.iter().find(|s| scene.contains(s.unix_ms));
        said.map(|s| printable(&s.text))
    });
    let at = Moment {
        at,
        rest,
        moving: progress.is_some(),
        exact: hit.is_some(),
    };
    match on_screen {
        // Where the words are.
        Some(m) => screen(
            open,
            &painter,
            picture,
            day,
            scene,
            &m.source,
            at,
            Size::Small,
        ),
        None if scene.screens.is_empty() => {
            let quote = quote.as_deref().unwrap_or("");
            paragraph(&painter, picture.shrink(10.0), quote, 14.0);
        }
        // All of them: which one matters cannot be told.
        None => {
            let (layout, size) = card_screens(&open.prefs, day, scene, at.at);
            let whole = layout.area(picture.shrink(2.0));
            for s in &layout.screens {
                let place = layout.rect(s, whole).shrink(0.5);
                screen(open, &painter, place, day, scene, &s.name, at, size);
            }
        }
    }
    // Above the pictures.
    if let Some(x) = progress {
        painter.vline(x, picture.y_range(), Stroke::new(1.5, ACCENT));
    }
    voice(&painter, picture, day, scene);

    let mut title = format!("{}  {} min", times::clock(scene.start), scene.minutes());
    if hit.is_some() {
        title = format!("{}  {title}", times::local(scene.start).strftime("%-d %b"));
    }
    let below = rect.left_top() + vec2(8.0, PICTURE + 5.0);
    let strong = ui.visuals().strong_text_color();
    let written = painter.text(
        below,
        Align2::LEFT_TOP,
        title,
        FontId::proportional(13.0),
        strong,
    );
    // With voice.
    if !scene.tracks.is_empty() {
        let place = Rect::from_min_size(written.right_top() + vec2(8.0, 1.0), vec2(13.0, 13.0));
        crate::chrome::microphone(&painter, place, strong);
    }
    let font = FontId::proportional(12.0);
    let line = below + vec2(0.0, 19.0);
    // Where the words were found, and how often: drawn, then the quote.
    let mut x = line.x;
    if let Some(h) = hit {
        let seen = h
            .matches
            .iter()
            .filter(|m| scene.screens.contains(&m.source))
            .count();
        let heard = h.matches.len() - seen;
        let icons: [(crate::chrome::Draw, usize); 2] = [
            (crate::chrome::screen, seen),
            (crate::chrome::microphone, heard),
        ];
        for (draw, n) in icons.into_iter().filter(|(_, n)| *n > 0) {
            draw(
                &painter,
                Rect::from_min_size(pos2(x, line.y + 1.0), vec2(12.0, 12.0)),
                strong,
            );
            let count = painter.text(
                pos2(x + 15.0, line.y),
                Align2::LEFT_TOP,
                n.to_string(),
                font.clone(),
                strong,
            );
            x = count.right() + 9.0;
        }
    }
    let mut job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping::truncate_at_width(rect.right() - 8.0 - x),
        ..Default::default()
    };
    match hit {
        Some(_) => {
            let plain = Color32::from_gray(200);
            let words = crate::scene::terms(&open.search.words);
            let quote = quote.unwrap_or_default();
            let near = near_mark(&quote, &words);
            if near.len() < quote.len() {
                job.append("…", 0.0, format(&font, plain));
            }
            marked(&mut job, near, &words, &font, plain);
        }
        None => job.append(
            &scene
                .screens
                .iter()
                .map(|s| open.prefs.label(s))
                .collect::<Vec<_>>()
                .join(" · "),
            0.0,
            format(&font, ui.visuals().weak_text_color()),
        ),
    }
    let galley = painter.layout_job(job);
    painter.galley(pos2(x, line.y), galley, Color32::GRAY);
    if response.hovered() {
        painter.rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.5, ACCENT),
            StrokeKind::Inside,
        );
    }
    response
        .clicked()
        .then(|| (at.at, on_screen.map(|m| m.source.clone())))
}

/// The moment a card shows.
#[derive(Clone, Copy)]
struct Moment {
    at: u64,
    /// Where it stops when the pointer is not on it.
    rest: u64,
    /// With the pointer on it.
    moving: bool,
    /// Where something was found: the picture must show it, even if that is
    /// slower (issue #4).
    exact: bool,
}

/// One screen of a card: its picture, or else its text.
#[allow(clippy::too_many_arguments)]
fn screen(
    open: &mut Open,
    painter: &egui::Painter,
    rect: Rect,
    day: &Day,
    scene: &Scene,
    name: &str,
    at: Moment,
    size: Size,
) {
    painter.rect_filled(rect, 1.0, Color32::from_gray(24));
    // At rest, the quickest there is; moving, every moment.
    let reduced = size == Size::Tiny || !at.moving;
    let want = if at.moving { Want::Scrub } else { Want::Rest };
    let pick = |when, reduced| match at.exact {
        true => found_shot(day, scene, name, when, reduced),
        false => card_shot(day, scene, name, when, reduced),
    };
    let Some(shot) = pick(at.at, reduced) else {
        let since = scene.start.saturating_sub(SINCE);
        if let Some(page) = day.page_at(name, at.at, since) {
            crate::scene::skeleton(painter, rect, page, None, &[]);
        }
        return;
    };
    let texture = open
        .pictures
        .get(&open.worker, shot, size, want)
        .or_else(|| {
            // While it comes, the one at rest.
            let resting = pick(at.rest, true)?;
            open.pictures.ready(resting, size)
        });
    if let Some(texture) = texture {
        let inner = ui::fit(texture.resolution_vec2(), rect);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(texture.id(), inner, uv, Color32::WHITE);
    }
}

/// Asks for the pictures of a card not seen yet, as it will show them.
fn get_ready(open: &mut Open, day: &Day, scene: &Scene) {
    let at = resting(day, scene);
    let (layout, size) = card_screens(&open.prefs, day, scene, at);
    for s in &layout.screens {
        if let Some(shot) = card_shot(day, scene, &s.name, at, true) {
            open.pictures.get(&open.worker, shot, size, Want::Near);
        }
    }
}

/// The screens of a card with nothing found on it, and the size of their
/// pictures.
pub fn card_screens(prefs: &Prefs, day: &Day, scene: &Scene, at: u64) -> (Layout, Size) {
    let mut placed = crate::scene::placed(day, scene, at);
    let wanted = |p: &Placed| prefs.shows(&p.name);
    // With none of them, as on another PC, all.
    if placed.iter().any(wanted) {
        placed.retain(wanted);
    }
    let layout = Layout::new(placed);
    let size = match layout.screens.len() {
        1 => Size::Small,
        _ => Size::Tiny,
    };
    (layout, size)
}

/// The picture of a screen on a card; with `reduced`, the reduced one of
/// about the same time, which is quicker to decode, if there is one.
pub fn card_shot<'a>(
    day: &'a Day,
    scene: &Scene,
    name: &str,
    at: u64,
    reduced: bool,
) -> Option<&'a Shot> {
    let shot = crate::scene::shot(day, scene, name, at)?;
    if !reduced {
        return Some(shot);
    }
    let near = day
        .shots_in(shot.unix_ms.saturating_sub(NEAR), shot.unix_ms + NEAR)
        .iter()
        .filter(|s| s.screen == name && !s.full);
    Some(
        near.min_by_key(|s| s.unix_ms.abs_diff(shot.unix_ms))
            .unwrap_or(shot),
    )
}

/// The picture of a screen on a card of something found: as `card_shot`,
/// but a reduced one only if it shows the same as the full one, since the
/// closest may be from before the words appeared or after they went (issue
/// #4).
fn found_shot<'a>(
    day: &'a Day,
    scene: &Scene,
    name: &str,
    at: u64,
    reduced: bool,
) -> Option<&'a Shot> {
    let shot = crate::scene::shot(day, scene, name, at)?;
    if !reduced || !shot.full {
        return Some(shot);
    }
    Some(same_reduced(day, shot).unwrap_or(shot))
}

/// The reduced picture showing what a full one shows: taken from its moment
/// on, before the screen changed again. Reduced pictures are stored less
/// often than full ones.
fn same_reduced<'a>(day: &'a Day, shot: &Shot) -> Option<&'a Shot> {
    day.shots_in(shot.unix_ms, shot.unix_ms + NEAR)
        .iter()
        .filter(|s| s.screen == shot.screen)
        .take_while(|s| !s.full || s.unix_ms == shot.unix_ms)
        .find(|s| !s.full)
}

/// Where a card stops when the pointer is not on it.
pub fn resting(day: &Day, scene: &Scene) -> u64 {
    scene
        .cover
        .and_then(|i| day.shots.get(i))
        .map_or(scene.start, |s| s.unix_ms)
}

/// Close enough, on a card.
const NEAR: u64 = 30_000;

/// A picture may have been stored this long before, if nothing changed.
pub const SINCE: u64 = 6 * 60 * 1000;

fn paragraph(painter: &egui::Painter, rect: Rect, text: &str, size: f32) {
    let galley = painter.layout(
        text.to_owned(),
        FontId::proportional(size),
        Color32::from_gray(190),
        rect.width(),
    );
    painter
        .with_clip_rect(rect)
        .galley(rect.min, galley, Color32::GRAY);
}

/// When somebody spoke, along the bottom.
fn voice(painter: &egui::Painter, rect: Rect, day: &Day, scene: &Scene) {
    let length = (scene.end - scene.start).max(1) as f32;
    for said in day.said.iter().filter(|s| scene.contains(s.unix_ms)) {
        let x = |at: u64| {
            let share = at.saturating_sub(scene.start) as f32 / length;
            rect.left() + rect.width() * share.min(1.0)
        };
        let bar = Rect::from_min_max(
            pos2(x(said.unix_ms), rect.bottom() - 4.0),
            pos2(x(said.end()).max(x(said.unix_ms) + 1.5), rect.bottom()),
        );
        painter.rect_filled(bar, 0.0, color(&said.track));
    }
}

pub fn color(track: &str) -> Color32 {
    if track == "microphone" {
        Color32::from_rgb(110, 200, 140)
    } else {
        Color32::from_rgb(110, 160, 240)
    }
}

/// Days along the right side: clicking goes there.
/// The dates, where they are among the cards: dragged or clicked, the cards
/// follow, and the wheel moves them as well.
fn scrubber(open: &mut Open, ui: &mut Ui) {
    let rail = &open.rail;
    if rail.starts.is_empty() || rail.total <= 0.0 {
        return;
    }
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let inner = rect.shrink2(vec2(6.0, 14.0));
    let room = (rail.total - rail.seen).max(1.0);
    let y = |at: f32| inner.top() + (at / room).clamp(0.0, 1.0) * inner.height();
    let at = |y: f32| ((y - inner.top()) / inner.height()).clamp(0.0, 1.0) * room;
    let painter = ui.painter_at(rect);
    let mut last_label = f32::MIN;
    for (date, start) in &rail.starts {
        let here = y(*start);
        painter.hline(
            inner.right() - 10.0..=inner.right(),
            here,
            Stroke::new(1.5, Color32::from_gray(120)),
        );
        if here - last_label >= 16.0 {
            painter.text(
                pos2(inner.right() - 14.0, here),
                Align2::RIGHT_CENTER,
                date.strftime("%-d %b").to_string(),
                FontId::proportional(11.0),
                ui.visuals().weak_text_color(),
            );
            last_label = here;
        }
    }
    // Where the cards seen are.
    let now = y(rail.top);
    let handle = Rect::from_min_max(
        pos2(inner.right() + 1.0, now - 2.0),
        pos2(inner.right() + 5.0, now + 22.0),
    );
    painter.rect_filled(handle, 2.0, ACCENT);
    painter.hline(
        inner.right() - 10.0..=inner.right(),
        now,
        Stroke::new(2.0, ACCENT),
    );

    let pointer = response.hover_pos().or(response.interact_pointer_pos());
    if let Some(p) = response.interact_pointer_pos() {
        open.scroll_to = Some(at(p.y));
    } else if response.hovered() {
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if wheel != 0.0 {
            open.scroll_to = Some((rail.top - wheel).clamp(0.0, room));
        }
    }
    // The day there, larger, beside the pointer.
    if let Some(date) = pointer.and_then(|p| rail.date_at(at(p.y))) {
        let p = pointer.unwrap_or_default();
        let galley = painter.layout_no_wrap(
            times::title(date),
            FontId::proportional(13.0),
            Color32::BLACK,
        );
        let place = Rect::from_min_size(
            pos2(
                rect.left() - galley.size().x - 18.0,
                p.y - galley.size().y / 2.0,
            ),
            galley.size(),
        );
        let bubble = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::unique("date bubble"),
        ));
        bubble.rect_filled(place.expand2(vec2(8.0, 4.0)), 4.0, ACCENT);
        bubble.galley(place.min, galley, Color32::BLACK);
    }
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

fn format(font: &FontId, color: Color32) -> egui::TextFormat {
    egui::TextFormat::simple(font.clone(), color)
}

/// Where in the text a word begins with one of the words searched for, and
/// how long that part is, in bytes.
fn marks(text: &str, words: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    let ends = text.char_indices().map(Some).chain([None]);
    for next in ends {
        let alnum = next.is_some_and(|(_, c)| c.is_alphanumeric());
        match (start, next) {
            (None, Some((at, _))) if alnum => start = Some(at),
            (Some(from), _) if !alnum => {
                let to = next.map_or(text.len(), |(at, _)| at);
                let word = &text[from..to];
                let lower = word.to_lowercase();
                let longest = words
                    .iter()
                    .filter(|w| lower.starts_with(w.as_str()))
                    .map(|w| w.chars().count())
                    .max();
                if let Some(n) = longest {
                    let length = word.char_indices().nth(n).map_or(word.len(), |(i, _)| i);
                    out.push((from, length));
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// The text from a little before the first mark: it must not be cut off.
fn near_mark<'a>(text: &'a str, words: &[String]) -> &'a str {
    const BEFORE: usize = 12;
    let Some((at, _)) = marks(text, words).first().copied() else {
        return text;
    };
    let chars: Vec<usize> = text[..at].char_indices().map(|(i, _)| i).collect();
    if chars.len() <= BEFORE {
        return text;
    }
    // From the start of a word, if there is one near.
    let from = chars[chars.len() - BEFORE];
    let from = text[from..at]
        .find(' ')
        .map_or(from, |space| from + space + 1);
    &text[from..]
}

/// The text, with the words searched for standing out.
fn marked(
    job: &mut egui::text::LayoutJob,
    text: &str,
    words: &[String],
    font: &FontId,
    plain: Color32,
) {
    let mut done = 0;
    for (from, length) in marks(text, words) {
        job.append(&text[done..from], 0.0, format(font, plain));
        job.append(&text[from..from + length], 0.0, format(font, ACCENT));
        done = from + length;
    }
    job.append(&text[done..], 0.0, format(font, plain));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_where_words_begin() {
        let words = vec!["19gb".to_owned(), "vr".to_owned()];
        let text = "19GB di VRAM, non 219GB";
        let found: Vec<&str> = marks(text, &words)
            .into_iter()
            .map(|(at, n)| &text[at..at + n])
            .collect();
        assert_eq!(found, ["19GB", "VR"]);
        assert!(marks("più è", &["è".to_owned()]).len() == 1);
    }

    #[test]
    fn starts_near_the_mark() {
        let words = vec!["mini".to_owned()];
        let text = "una frase piuttosto lunga prima di un Mini";
        let near = near_mark(text, &words);
        assert!(
            near.starts_with("di un") || near.starts_with("prima"),
            "{near}"
        );
        assert_eq!(near_mark("un Mini", &words), "un Mini");
    }
}
